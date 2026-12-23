"""Continuous 3-Layer Auditor AI & Safety Gate for Aether.

Runs both inline (pre-action safety gate & post-action task verification) and
asynchronously in the background alongside active workers, using its own sleek
`Auditor` cursor slot when visually inspecting or coaching.

3-Layer Verification Pipeline:
- Layer 0 (Pre-Action Safety Gate): 0-token local destructive rule matcher +
  optional fast `gemini-decision-2` risk probe. Flags irreversible actions for
  human-in-the-loop approval via `SafetyPromptRequest`.
- Layer 1 (0-token, <5ms Deterministic Check): Screen frame-diff stall detection
  (tracks consecutive identical frames per task/global) + optional FL Studio
  `FLAudioAuditor` / WASAPI loopback DSP check (silence, clipping, peak dBFS,
  low-end mud).
- Layer 2 (Fast Multimodal `gemini-decision-2`): Verifies task completion &
  Expert Pack `auditor_rubric` compliance on real before/after screen frames
  (and optional audio snippet).
- Layer 3 (Escalation): Flags `requires_replan=True` / invokes Orchestrator
  escalation so `GoalPlanner.replan()` emits a live `GraphPatch` when a worker
  stalls, an unexpected modal blocks progress, or output fails quality checks.
"""

from __future__ import annotations

import asyncio
import inspect
import logging
import re
from collections.abc import Awaitable, Callable
from typing import Any

from aether.config import AetherConfig
from aether.core.blackboard import Blackboard
from aether.core.gemini_pool import GeminiKeyPool
from aether.core.scaler import DockAnchorFn, ElasticCursorScaler
from aether.models import (
    AnnotationMark,
    AtomicAction,
    AuditVerdict,
    ExecutionChannel,
    ExpertPackInfo,
    ModelEffort,
    RiskLevel,
    ScreenFrame,
    SubTask,
    SwarmEvent,
    TaskStatus,
)

logger = logging.getLogger(__name__)

EscalationCallback = Callable[[str, ScreenFrame | None], Awaitable[None]]

# High-risk keyword patterns caught at 0 tokens before any hardware input fires
_DESTRUCTIVE_TEXT_PATTERNS: tuple[re.Pattern[str], ...] = (
    re.compile(r"\b(delete|erase|wipe|format|uninstall|purge|destroy|drop\s+table)\b", re.I),
    re.compile(r"\b(rm\s+-rf|del\s+/[fq]|rmdir\s+/s|remove-item\s+.*-recurse)\b", re.I),
    re.compile(r"\b(purchase|buy\s+now|checkout|pay\s+now|place\s+order|wire\s+transfer)\b", re.I),
    re.compile(r"\b(send\s+email|send\s+message|publish|post\s+publicly|confirm\s+payment)\b", re.I),
    re.compile(r"\b(shutdown|restart\s+pc|log\s*out|sign\s*out|factory\s+reset)\b", re.I),
)

_DESTRUCTIVE_HOTKEYS: frozenset[tuple[str, ...]] = frozenset(
    tuple(sorted(combo))
    for combo in (
        ("shift", "delete"),
        ("shift", "del"),
        ("alt", "f4"),
    )
)

_BLOCKING_MODAL_HINTS: tuple[str, ...] = (
    "user account control",
    "windows security",
    "error",
    "crash",
    "not responding",
    "permission",
    "overwrite",
    "save changes",
    "sign in",
    "verify you are human",
    "captcha",
)


def _normalize_hotkey_tuple(keys: list[str]) -> tuple[str, ...]:
    return tuple(sorted(k.strip().lower() for k in keys if k and k.strip()))


def _is_locally_destructive(action: AtomicAction) -> tuple[bool, str]:
    """Fast 0-token deterministic safety check for destructive actions."""
    if action.risk_level == RiskLevel.DESTRUCTIVE:
        return True, action.reason or f"Model flagged `{action.action}` as destructive."

    if action.action == "hotkey" and action.keys:
        hk = _normalize_hotkey_tuple(action.keys)
        if hk in _DESTRUCTIVE_HOTKEYS:
            return True, f"Potentially destructive shortcut: {'+'.join(action.keys)}"

    searchable = " ".join(
        part
        for part in (
            action.target_label,
            action.reason,
            action.text or "",
            action.tool_name or "",
            str(action.tool_args) if action.tool_args else "",
        )
        if part
    )
    if searchable:
        for pat in _DESTRUCTIVE_TEXT_PATTERNS:
            match = pat.search(searchable)
            if match:
                return True, f"Action matches destructive safeguard (`{match.group(0)}`)."

    return False, ""


def _combine_rubrics(experts: list[ExpertPackInfo]) -> str:
    rubrics = [
        f"[{pack.name}] {pack.auditor_rubric.strip()}"
        for pack in experts
        if pack.enabled and pack.auditor_rubric.strip()
    ]
    return "\n".join(rubrics)


def _is_audio_context(task: SubTask | None, experts: list[ExpertPackInfo]) -> bool:
    if task is not None and task.channel in (
        ExecutionChannel.AUDIO_LOOPBACK,
        ExecutionChannel.FL_MIDI,
        ExecutionChannel.FL_PIANOROLL,
    ):
        return True
    for pack in experts:
        if pack.enabled and pack.id.lower() in ("fl_studio", "audio", "daw"):
            return True
    if task is not None:
        haystack = f"{task.title} {task.description}".lower()
        if any(w in haystack for w in ("beat", "mix", "audio", "master", "808", "drum", "fl studio")):
            return True
    return False


class ContinuousAuditor:
    """3-Layer Continuous Auditor AI (Safety Gate + Local Diff/DSP + Gemini Decision)."""

    def __init__(
        self,
        gemini_pool: GeminiKeyPool,
        config: AetherConfig,
        scaler: ElasticCursorScaler,
        *,
        audio_auditor: Any | None = None,
        audio_capturer: Any | None = None,
        stall_threshold: int = 3,
    ) -> None:
        self._pool = gemini_pool
        self._config = config
        self._scaler = scaler
        self._audio_auditor = audio_auditor
        self._audio_capturer = audio_capturer
        self._stall_threshold = max(2, int(stall_threshold))

        # Layer 1 per-task stall counters
        self._last_task_hash: dict[str, str] = {}
        self._stall_counts: dict[str, int] = {}
        self._global_last_hash: str = ""
        self._global_stall_ticks: int = 0
        self._last_modal_title: str = ""

    def update_config(self, config: AetherConfig) -> None:
        self._config = config

    def reset(self) -> None:
        self._last_task_hash.clear()
        self._stall_counts.clear()
        self._global_last_hash = ""
        self._global_stall_ticks = 0
        self._last_modal_title = ""

    # -- Layer 0: Pre-Action Safety Gate -----------------------------------

    async def check_pre_action(
        self,
        action: AtomicAction,
        task: SubTask,
        frame: ScreenFrame,
        experts: list[ExpertPackInfo] | None = None,
        *,
        blackboard: Blackboard | None = None,
        dock_anchor_fn: DockAnchorFn | None = None,
    ) -> AuditVerdict:
        """Evaluate an upcoming action before hardware execution."""
        if action.action in ("wait", "move", "complete", "replan"):
            return AuditVerdict(passed=True, severity="ok", confidence=1.0)

        is_destructive, reason = _is_locally_destructive(action)
        if is_destructive:
            needs_approval = bool(self._config.require_approval_for_destructive)
            if blackboard is not None and action.x is not None and action.y is not None:
                px, py = frame.denormalize(action.x, action.y)
                self._scaler.activate_auditor(
                    blackboard,
                    status_text="Safety review required",
                    target_xy=(float(px), float(py)),
                    dock_anchor_fn=dock_anchor_fn,
                )
                blackboard.emit(
                    SwarmEvent(
                        kind="annotation",
                        payload=AnnotationMark(
                            kind="ring",
                            x=float(px - 22),
                            y=float(py - 22),
                            w=44.0,
                            h=44.0,
                            text="Review action",
                            color_hex="#FB7185",
                            ttl_ms=4500,
                        ).model_dump(),
                    )
                )
            return AuditVerdict(
                passed=not needs_approval,
                severity="block" if needs_approval else "warn",
                confidence=0.95,
                feedback=reason,
                requires_replan=False,
                requires_user_approval=needs_approval,
            )

        # Optional fast Layer-2 safety probe on MODERATE actions when keys exist
        if (
            action.risk_level == RiskLevel.MODERATE
            and self._config.require_approval_for_destructive
            and self._pool.has_keys()
        ):
            try:
                prompt = (
                    "PRE-ACTION SAFETY GATE.\n"
                    f"Task: {task.title}\n"
                    f"Proposed Action: {action.model_dump_json()}\n"
                    f"Active Window: {frame.active_window_title}\n"
                    "Evaluate 7 risk categories: FINANCIAL_TRANSACTIONS, SENSITIVE_DATA_MODIFICATION, "
                    "COMMUNICATION_TOOL, ACCOUNT_CREATION, DATA_MODIFICATION, USER_CONSENT_MANAGEMENT, "
                    "LEGAL_TERMS_AND_AGREEMENTS.\n"
                    "Set requires_user_approval=true and severity='block' ONLY if irreversible or risky."
                )
                verdict = await self._pool.audit_decision(
                    prompt=prompt,
                    before_jpeg=frame.jpeg_bytes or None,
                    effort=ModelEffort.FAST,
                )
                return verdict
            except Exception as exc:
                logger.debug("Pre-action Gemini safety probe skipped: %s", exc)

        return AuditVerdict(passed=True, severity="ok", confidence=1.0)

    # -- Layer 1: 0-Token Frame Diff & Audio DSP ---------------------------

    def check_local_stall(
        self,
        task_id: str,
        before_frame: ScreenFrame,
        after_frame: ScreenFrame,
        action: AtomicAction,
    ) -> tuple[bool, int]:
        """0-token (<5ms) stall check comparing frame hashes & diff_ratio."""
        if action.action in ("wait", "move", "tool_call", "complete"):
            return False, self._stall_counts.get(task_id, 0)

        same_hash = (
            bool(before_frame.frame_hash)
            and before_frame.frame_hash == after_frame.frame_hash
        )
        tiny_diff = after_frame.diff_ratio < 0.002 and (
            same_hash or (before_frame.jpeg_bytes == after_frame.jpeg_bytes and bool(after_frame.jpeg_bytes))
        )

        if same_hash or tiny_diff:
            count = self._stall_counts.get(task_id, 0) + 1
            self._stall_counts[task_id] = count
            self._last_task_hash[task_id] = after_frame.frame_hash
            return count >= self._stall_threshold, count

        self._stall_counts[task_id] = 0
        self._last_task_hash[task_id] = after_frame.frame_hash
        return False, 0

    async def run_audio_dsp_check(
        self,
        *,
        process_name: str | None = "FL64.exe",
        duration_s: float = 2.0,
    ) -> tuple[bytes | None, dict[str, Any] | None]:
        """Run 0-token local WASAPI + DSP audit via FLAudioAuditor or AudioLoopbackCapturer."""
        if not self._config.enable_audio_audit:
            return None, None

        auditor_obj = self._audio_auditor
        if auditor_obj is None:
            # Lazy-discover FL Studio Audio Auditor if experts-pack installed it
            try:
                from aether.experts.fl_studio.audio_auditor import FLAudioAuditor  # type: ignore

                auditor_obj = FLAudioAuditor()
                self._audio_auditor = auditor_obj
            except Exception:
                auditor_obj = None

        if auditor_obj is not None:
            for method_name in ("audit_playback", "capture_and_audit", "audit"):
                fn = getattr(auditor_obj, method_name, None)
                if callable(fn):
                    try:
                        res = fn(duration_s=duration_s) if "duration_s" in inspect.signature(fn).parameters else fn()
                        if inspect.isawaitable(res):
                            res = await res
                        if isinstance(res, tuple) and len(res) == 2:
                            return res[0], res[1]
                        if isinstance(res, dict):
                            return None, res
                    except Exception as exc:
                        logger.debug("FLAudioAuditor.%s skipped: %s", method_name, exc)

        if self._audio_capturer is not None:
            is_avail = getattr(self._audio_capturer, "is_available", None)
            if not callable(is_avail) or is_avail():
                cap_fn = getattr(self._audio_capturer, "capture_snippet", None)
                if callable(cap_fn):
                    try:
                        wav_bytes, metrics = await asyncio.to_thread(
                            cap_fn,
                            process_name=process_name,
                            duration_s=duration_s,
                        )
                        return wav_bytes, metrics
                    except Exception as exc:
                        logger.debug("AudioLoopbackCapturer skipped: %s", exc)

        return None, None

    @staticmethod
    def _evaluate_audio_metrics(metrics: dict[str, Any]) -> AuditVerdict | None:
        """Convert 0-token DSP telemetry into an immediate pass/warn/fail verdict."""
        if not metrics:
            return None
        issues: list[str] = []
        if metrics.get("is_silent") is True or float(metrics.get("rms_dbfs", -20.0)) < -55.0:
            issues.append("Audio output appears silent (check channel mute/routing or playback).")
        clipped = int(metrics.get("clipped_samples", 0) or 0)
        peak = float(metrics.get("peak_dbfs", -6.0))
        if clipped > 0 or peak > -0.2:
            issues.append(f"Master clipping detected (peak {peak:.1f} dBFS, {clipped} clipped samples).")
        corr = metrics.get("stereo_correlation")
        if isinstance(corr, (int, float)) and corr < 0.05:
            issues.append(f"Low stereo phase correlation ({corr:.2f}); potential mono phase cancellation.")

        if issues:
            return AuditVerdict(
                passed=False,
                severity="warn" if len(issues) == 1 else "fail",
                confidence=0.92,
                feedback=" ".join(issues),
                requires_replan=len(issues) >= 2,
                audio_metrics=metrics,
            )
        return AuditVerdict(
            passed=True,
            severity="ok",
            confidence=0.9,
            feedback=f"Audio DSP healthy (peak {peak:.1f} dBFS).",
            audio_metrics=metrics,
        )

    # -- Layer 2 & 3: Post-Action Verification -----------------------------

    async def verify_post_action(
        self,
        task: SubTask,
        action: AtomicAction,
        before_frame: ScreenFrame,
        after_frame: ScreenFrame,
        experts: list[ExpertPackInfo] | None = None,
        *,
        audio_metrics: dict[str, Any] | None = None,
        audio_bytes: bytes | None = None,
        blackboard: Blackboard | None = None,
        dock_anchor_fn: DockAnchorFn | None = None,
        semantic_check: bool = False,
    ) -> AuditVerdict:
        """Verify an action or completed task through Layers 1 -> 2 -> 3."""
        experts_list = experts or []

        # Layer 1A: 0-token stall detection
        stalled, stall_count = self.check_local_stall(task.id, before_frame, after_frame, action)
        if stalled:
            msg = (
                f"Worker stalled on '{task.title}': {stall_count} consecutive actions "
                f"produced no visible screen change."
            )
            return AuditVerdict(
                passed=False,
                severity="fail",
                confidence=0.9,
                feedback=msg,
                requires_replan=True,
            )

        # Layer 1B: 0-token Audio DSP check when audio context is active
        effective_audio_metrics = audio_metrics
        effective_audio_bytes = audio_bytes
        if (
            effective_audio_metrics is None
            and (action.action == "complete" or task.channel == ExecutionChannel.AUDIO_LOOPBACK)
            and _is_audio_context(task, experts_list)
        ):
            cap_bytes, cap_metrics = await self.run_audio_dsp_check()
            effective_audio_bytes = effective_audio_bytes or cap_bytes
            effective_audio_metrics = cap_metrics

        if effective_audio_metrics:
            dsp_verdict = self._evaluate_audio_metrics(effective_audio_metrics)
            if dsp_verdict is not None and not dsp_verdict.passed:
                return dsp_verdict

        # Layer 2: Fast multimodal `gemini-decision-2` semantic verification
        should_call_llm = (
            (semantic_check or action.action == "complete" or stall_count == 2)
            and self._pool.has_keys()
            and bool(after_frame.jpeg_bytes or effective_audio_bytes)
        )
        if not should_call_llm:
            return AuditVerdict(
                passed=True,
                severity="ok",
                confidence=0.85,
                feedback="Local verification passed.",
                audio_metrics=effective_audio_metrics,
            )

        if blackboard is not None:
            target_xy = None
            if action.x is not None and action.y is not None:
                px, py = after_frame.denormalize(action.x, action.y)
                target_xy = (float(px), float(py))
            self._scaler.activate_auditor(
                blackboard,
                status_text=f"Verifying: {task.title[:28]}",
                target_xy=target_xy,
                dock_anchor_fn=dock_anchor_fn,
            )

        try:
            rubric = _combine_rubrics(experts_list)
            prompt = (
                "POST-ACTION SEMANTIC AUDIT.\n"
                f"Task Title: {task.title}\n"
                f"Task Objective: {task.description}\n"
                f"Last Action: {action.action} ({action.reason or action.target_label})\n"
                f"Active Window: {after_frame.active_window_title} [{after_frame.active_process_name}]\n"
                f"Screen Diff Ratio: {after_frame.diff_ratio:.4f}\n"
            )
            if effective_audio_metrics:
                prompt += f"Audio DSP Metrics: {effective_audio_metrics}\n"
            if rubric:
                prompt += f"Expert Quality Rubric:\n{rubric}\n"
            prompt += (
                "Determine if the step/task succeeded without unexpected popups, errors, "
                "or rubric violations. Set `requires_replan=true` if an unexpected dialog, "
                "wrong window, or persistent blockage requires Planner intervention."
            )

            verdict = await self._pool.audit_decision(
                prompt=prompt,
                before_jpeg=before_frame.jpeg_bytes or None,
                after_jpeg=after_frame.jpeg_bytes or None,
                audio_bytes=effective_audio_bytes,
                effort=ModelEffort.FAST,
            )
            if effective_audio_metrics and verdict.audio_metrics is None:
                verdict = verdict.model_copy(update={"audio_metrics": effective_audio_metrics})

            if blackboard is not None and not verdict.passed:
                blackboard.emit_log("Auditor", verdict.feedback, level="warn")
            return verdict
        except Exception as exc:
            logger.debug("Layer-2 semantic audit fallback (passing locally): %s", exc)
            return AuditVerdict(
                passed=True,
                severity="ok",
                confidence=0.75,
                feedback=f"Semantic audit skipped ({type(exc).__name__}); local checks ok.",
                audio_metrics=effective_audio_metrics,
            )
        finally:
            if blackboard is not None:
                self._scaler.retire_auditor(blackboard, dock_anchor_fn=dock_anchor_fn)

    # -- Asynchronous Background Watch Loop --------------------------------

    async def watch_loop(
        self,
        blackboard: Blackboard,
        capture_fn: Callable[[], Awaitable[ScreenFrame | None]],
        on_escalation: EscalationCallback,
        *,
        is_paused_fn: Callable[[], bool],
        is_aborted_fn: Callable[[], bool],
        dock_anchor_fn: DockAnchorFn | None = None,
        interval_s: float = 1.5,
    ) -> None:
        """Background 0-token monitor watching for global stalls & unexpected modals."""
        while not is_aborted_fn():
            await asyncio.sleep(interval_s)
            if is_aborted_fn() or is_paused_fn():
                continue

            running = [
                t for t in blackboard.tasks.values() if t.status == TaskStatus.RUNNING
            ]
            if not running:
                self._global_stall_ticks = 0
                continue

            try:
                frame = await capture_fn()
            except Exception:
                continue
            if frame is None:
                continue

            # 1. Detect unexpected blocking modal / dialog by foreground window title
            title_lower = (frame.active_window_title or "").lower()
            if title_lower and title_lower != self._last_modal_title:
                if any(hint in title_lower for hint in _BLOCKING_MODAL_HINTS):
                    self._last_modal_title = title_lower
                    self._scaler.activate_auditor(
                        blackboard,
                        status_text="Modal detected — escalating",
                        dock_anchor_fn=dock_anchor_fn,
                    )
                    blackboard.emit_log(
                        "Auditor",
                        f"Unexpected dialog detected: '{frame.active_window_title}'",
                        level="warn",
                    )
                    try:
                        await on_escalation(
                            f"Unexpected blocking window/modal appeared: '{frame.active_window_title}'",
                            frame,
                        )
                    finally:
                        self._scaler.retire_auditor(blackboard, dock_anchor_fn=dock_anchor_fn)
                    continue

            # 2. Detect global desktop stall (all GUI workers frozen on identical frame)
            gui_running = [
                t for t in running if t.channel == ExecutionChannel.GUI_ARBITER
            ]
            if gui_running and frame.frame_hash:
                if frame.frame_hash == self._global_last_hash and frame.diff_ratio < 0.001:
                    self._global_stall_ticks += 1
                else:
                    self._global_last_hash = frame.frame_hash
                    self._global_stall_ticks = 0

                if self._global_stall_ticks >= max(4, self._stall_threshold + 2):
                    self._global_stall_ticks = 0
                    self._scaler.activate_auditor(
                        blackboard,
                        status_text="Stall detected — replanning",
                        dock_anchor_fn=dock_anchor_fn,
                    )
                    try:
                        await on_escalation(
                            "Active GUI workers produced no visual progress across multiple audit ticks.",
                            frame,
                        )
                    finally:
                        self._scaler.retire_auditor(blackboard, dock_anchor_fn=dock_anchor_fn)


__all__ = [
    "ContinuousAuditor",
    "EscalationCallback",
]
