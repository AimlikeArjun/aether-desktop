"""Persistent configuration and pooled Google AI Studio API key management.

Settings are stored locally at:
- Windows:     %APPDATA%/Aether/config.json
- Linux/macOS: ~/.config/aether/config.json
(Can be overridden with the AETHER_CONFIG_DIR environment variable.)

Optional environment / `.env` variables:
- GEMINI_API_KEYS: comma-, semicolon-, or newline-separated Google AI Studio keys
  (ideally created under separate GCP projects to multiply free-tier RPM/RPD).
- GEMINI_API_KEY:  single fallback Google AI Studio key.
"""

from __future__ import annotations

import json
import logging
import os
import re
import sys
from pathlib import Path
from typing import Any

from pydantic import BaseModel, Field, field_validator

from aether.models import ActionPace, ModelEffort

logger = logging.getLogger(__name__)


# ---------------------------------------------------------------------------
# Default Late-2026 + Stable Free-Tier Gemini Model Waterfalls
# ---------------------------------------------------------------------------

DEFAULT_WORKER_MODELS: list[str] = [
    "gemini-3.5-flash-lite",
    "gemini-3.1-flash-lite",
    "gemini-2.5-flash",
    "gemini-2.5-flash-lite",
]

DEFAULT_PLANNER_MODELS: list[str] = [
    "gemini-helium",
    "gemini-3.8-flash",
    "gemini-3.6-flash",
    "gemini-3.5-flash-lite",
    "gemini-2.5-flash",
]

DEFAULT_AUDITOR_MODELS: list[str] = [
    "gemini-decision-2",
    "gemini-decision-1",
    "gemini-3.5-flash-lite",
    "gemini-2.5-flash-lite",
]


# ---------------------------------------------------------------------------
# Key Masking & Path Helpers (Dev + PyInstaller Frozen .exe)
# ---------------------------------------------------------------------------


def mask_key(key: str) -> str:
    """Mask an API key (`AQ.*` or `AIza*`) so raw credentials are never logged or shown."""
    cleaned = (key or "").strip()
    if not cleaned:
        return "<empty>"
    if len(cleaned) <= 8:
        return "****"
    return f"{cleaned[:4]}...{cleaned[-4:]}"


def get_bundle_root() -> Path:
    """Return the package root in both dev source checkouts and PyInstaller frozen bundles."""
    meipass = getattr(sys, "_MEIPASS", None)
    if getattr(sys, "frozen", False) and meipass:
        return Path(meipass)
    return Path(__file__).resolve().parent.parent


def get_builtin_experts_dir() -> Path:
    """Resolve the bundled `aether/experts` directory in dev and PyInstaller frozen `.exe`."""
    root = get_bundle_root()
    candidates = [
        root / "aether" / "experts",
        root / "experts",
        Path(__file__).resolve().parent / "experts",
    ]
    for candidate in candidates:
        if candidate.is_dir():
            return candidate
    return candidates[0]


def get_config_dir() -> Path:
    """Return the platform-appropriate Aether configuration directory."""
    override = os.environ.get("AETHER_CONFIG_DIR", "").strip()
    if override:
        return Path(override).expanduser()

    if sys.platform == "win32" or os.name == "nt":
        appdata = os.environ.get("APPDATA", "").strip()
        if appdata:
            return Path(appdata) / "Aether"
        return Path.home() / "AppData" / "Roaming" / "Aether"

    xdg = os.environ.get("XDG_CONFIG_HOME", "").strip()
    if xdg:
        return Path(xdg).expanduser() / "aether"
    return Path.home() / ".config" / "aether"


def get_config_path() -> Path:
    """Return the default path to Aether's config.json file."""
    return get_config_dir() / "config.json"


# ---------------------------------------------------------------------------
# Config Models
# ---------------------------------------------------------------------------


class ApiKeyEntry(BaseModel):
    """A single Google AI Studio API key (`AQ.*` or `AIza*`) in the rotation pool."""

    label: str = "Project 1"
    key: str
    project_hint: str = ""
    enabled: bool = True

    @field_validator("key", mode="before")
    @classmethod
    def _strip_key(cls, v: Any) -> str:
        # Zero prefix restrictions: accepts AQ.* (Auth keys), AIza*, and any valid key
        return str(v or "").strip()

    @field_validator("label", "project_hint", mode="before")
    @classmethod
    def _strip_meta(cls, v: Any) -> str:
        return str(v or "").strip()

    def masked(self) -> str:
        """Return safely masked representation of the API key."""
        return mask_key(self.key)

    def __repr__(self) -> str:
        return (
            f"ApiKeyEntry(label={self.label!r}, key={self.masked()!r}, "
            f"project_hint={self.project_hint!r}, enabled={self.enabled!r})"
        )

    def __str__(self) -> str:
        return self.__repr__()


class AetherConfig(BaseModel):
    """Top-level persistent user configuration for Aether."""

    api_keys: list[ApiKeyEntry] = Field(default_factory=list)
    worker_models: list[str] = Field(default_factory=lambda: list(DEFAULT_WORKER_MODELS))
    planner_models: list[str] = Field(default_factory=lambda: list(DEFAULT_PLANNER_MODELS))
    auditor_models: list[str] = Field(default_factory=lambda: list(DEFAULT_AUDITOR_MODELS))
    use_native_computer_use: bool = False
    max_cursors: int = Field(default=5, ge=1, le=8)
    min_idle_dock_ms: int = Field(default=350, ge=250, le=30000)
    model_effort: ModelEffort = ModelEffort.BALANCED
    action_pace: ActionPace = ActionPace.TURBO
    dock_opacity: float = Field(default=0.88, ge=0.35, le=1.0)
    enable_audio_audit: bool = True
    require_approval_for_destructive: bool = True
    disabled_experts: list[str] = Field(default_factory=list)

    @field_validator("max_cursors", mode="before")
    @classmethod
    def _clamp_max_cursors(cls, v: Any) -> int:
        return max(1, min(8, int(v)))

    @field_validator("min_idle_dock_ms", mode="before")
    @classmethod
    def _clamp_idle_dock_ms(cls, v: Any) -> int:
        return max(250, min(30000, int(v)))

    @field_validator("dock_opacity", mode="before")
    @classmethod
    def _clamp_opacity(cls, v: Any) -> float:
        return max(0.35, min(1.0, float(v)))

    @field_validator("worker_models", "planner_models", "auditor_models", mode="after")
    @classmethod
    def _clean_model_lists(cls, v: list[str]) -> list[str]:
        return [m.strip() for m in v if isinstance(m, str) and m.strip()]

    def active_api_keys(self) -> list[ApiKeyEntry]:
        """Return enabled entries that contain a non-empty key."""
        return [entry for entry in self.api_keys if entry.enabled and entry.key]

    def has_api_keys(self) -> bool:
        """True when at least one active API key is configured."""
        return bool(self.active_api_keys())

    def redacted_summary(self) -> dict[str, Any]:
        """Return a safe diagnostic dictionary with all API keys masked."""
        data = self.model_dump(mode="json")
        data["api_keys"] = [
            {
                "label": entry.label,
                "key": entry.masked(),
                "project_hint": entry.project_hint,
                "enabled": entry.enabled,
            }
            for entry in self.api_keys
        ]
        return data


# ---------------------------------------------------------------------------
# Optional .env Parsing (Zero Extra Runtime Dependencies)
# ---------------------------------------------------------------------------


def _parse_dotenv_file(path: Path) -> dict[str, str]:
    """Parse simple KEY=VALUE lines from a .env file without mutating os.environ."""
    parsed: dict[str, str] = {}
    if not path.is_file():
        return parsed
    try:
        content = path.read_text(encoding="utf-8")
    except OSError:
        return parsed

    for raw_line in content.splitlines():
        line = raw_line.strip()
        if not line or line.startswith("#") or "=" not in line:
            continue
        if line.startswith("export "):
            line = line[len("export "):].strip()
        key, _, val = line.partition("=")
        key = key.strip()
        val = val.strip()
        if not key:
            continue
        if len(val) >= 2 and val[0] == val[-1] and val[0] in ("'", '"'):
            val = val[1:-1]
        elif " #" in val:
            val = val.split(" #", 1)[0].strip()
        parsed[key] = val
    return parsed


def _collect_env_keys(extra_env_dirs: list[Path] | None = None) -> list[str]:
    """Collect deduplicated Gemini API keys from `.env` files and process env."""
    env_values: dict[str, str] = {}
    candidate_dirs: list[Path] = [
        get_config_dir(),
        get_bundle_root(),
        Path.cwd(),
    ]
    if getattr(sys, "frozen", False):
        candidate_dirs.append(Path(sys.executable).resolve().parent)
    if extra_env_dirs:
        candidate_dirs.extend(extra_env_dirs)

    seen_files: set[Path] = set()
    for directory in candidate_dirs:
        dotenv_path = directory / ".env"
        try:
            resolved = dotenv_path.resolve()
        except OSError:
            continue
        if resolved in seen_files:
            continue
        seen_files.add(resolved)
        env_values.update(_parse_dotenv_file(resolved))

    # Process environment takes precedence over .env files.
    for var_name in ("GEMINI_API_KEYS", "GEMINI_API_KEY"):
        proc_val = os.environ.get(var_name)
        if proc_val:
            env_values[var_name] = proc_val

    raw_keys: list[str] = []
    multi = env_values.get("GEMINI_API_KEYS", "")
    if multi:
        for token in re.split(r"[,;\n]+", multi):
            cleaned = token.strip()
            if cleaned:
                raw_keys.append(cleaned)

    single = env_values.get("GEMINI_API_KEY", "").strip()
    if single:
        raw_keys.append(single)

    deduped: list[str] = []
    seen: set[str] = set()
    for key in raw_keys:
        if key not in seen:
            seen.add(key)
            deduped.append(key)
    return deduped


# ---------------------------------------------------------------------------
# Load & Save Helpers
# ---------------------------------------------------------------------------


def load_config(
    config_path: Path | None = None,
    *,
    load_env: bool = True,
) -> AetherConfig:
    """Load AetherConfig from disk and merge any optional .env / env API keys."""
    path = config_path or get_config_path()
    cfg = AetherConfig()

    if path.is_file():
        try:
            raw_text = path.read_text(encoding="utf-8")
            raw_data = json.loads(raw_text)
            if isinstance(raw_data, dict):
                cfg = AetherConfig.model_validate(raw_data)
        except Exception as exc:
            logger.warning(
                "Failed to load Aether config from %s (%s); using defaults.",
                path,
                type(exc).__name__,
            )

    if load_env:
        existing_keys = {entry.key for entry in cfg.api_keys if entry.key}
        env_keys = _collect_env_keys(extra_env_dirs=[path.parent])
        env_idx = 1
        for key in env_keys:
            if key not in existing_keys:
                cfg.api_keys.append(
                    ApiKeyEntry(
                        label=f"Env Project {env_idx}",
                        key=key,
                        project_hint=f"env-{env_idx}",
                        enabled=True,
                    )
                )
                existing_keys.add(key)
                env_idx += 1

    return cfg


def save_config(cfg: AetherConfig, config_path: Path | None = None) -> Path:
    """Persist AetherConfig atomically to disk with restrictive POSIX permissions."""
    path = config_path or get_config_path()
    path.parent.mkdir(parents=True, exist_ok=True)

    payload = json.dumps(cfg.model_dump(mode="json"), indent=2, ensure_ascii=False) + "\n"
    tmp_path = path.with_name(f"{path.name}.tmp")
    tmp_path.write_text(payload, encoding="utf-8")
    if os.name != "nt":
        try:
            os.chmod(tmp_path, 0o600)
        except OSError:
            pass
    os.replace(tmp_path, path)
    logger.info(
        "Saved Aether config to %s (%d configured key(s)).",
        path,
        len(cfg.api_keys),
    )
    return path


__all__ = [
    "DEFAULT_AUDITOR_MODELS",
    "DEFAULT_PLANNER_MODELS",
    "DEFAULT_WORKER_MODELS",
    "AetherConfig",
    "ApiKeyEntry",
    "get_builtin_experts_dir",
    "get_bundle_root",
    "get_config_dir",
    "get_config_path",
    "load_config",
    "mask_key",
    "save_config",
]
