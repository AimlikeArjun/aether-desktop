"""Core AI swarm, Gemini router, elastic cursor scaler, and orchestrator."""

from aether.core.auditor import ContinuousAuditor
from aether.core.blackboard import Blackboard, LiveBlackboard
from aether.core.gemini_pool import (
    AllKeysExhaustedError,
    ClientMode,
    GeminiClient,
    GeminiKeyPool,
    GeminiPoolError,
    GeminiSDKMissingError,
    KeyModelQuotaState,
    KeyPool,
    NoApiKeysConfiguredError,
)
from aether.core.orchestrator import AsyncInputArbiter, SwarmOrchestrator
from aether.core.planner import GoalPlanner, SwarmPlanner
from aether.core.scaler import JEWEL_CURSOR_PALETTE, ElasticCursorScaler, infer_cursor_name
from aether.core.worker import AutonomousWorker, CursorWorker

__all__ = [
    "JEWEL_CURSOR_PALETTE",
    "AllKeysExhaustedError",
    "AsyncInputArbiter",
    "AutonomousWorker",
    "Blackboard",
    "ClientMode",
    "ContinuousAuditor",
    "CursorWorker",
    "ElasticCursorScaler",
    "GeminiClient",
    "GeminiKeyPool",
    "GeminiPoolError",
    "GeminiSDKMissingError",
    "GoalPlanner",
    "KeyModelQuotaState",
    "KeyPool",
    "LiveBlackboard",
    "NoApiKeysConfiguredError",
    "SwarmOrchestrator",
    "SwarmPlanner",
    "infer_cursor_name",
]
