"""Pluggable Expert Pack Registry & Loader for Aether.

Discovers both:
1. Built-in packs under ``aether/experts/*`` (``general_windows``, ``fl_studio``, ...)
2. User custom packs under ``get_config_dir() / "experts" / *``

Parses ``expert.yaml`` (using ``PyYAML`` if installed, with a clean stdlib YAML
fallback parser so it never crashes if PyYAML is absent), plus ``manifest.json``,
``knowledge.md``, ``shortcuts.json``, and ``auditor_rubric.md``.
"""

from __future__ import annotations

import fnmatch
import importlib
import inspect
import json
import logging
import os
import platform
import re
import shutil
import sys
from pathlib import Path
from typing import Any, Callable

from aether.config import get_builtin_experts_dir, get_config_dir
from aether.models import ExpertPackInfo

logger = logging.getLogger(__name__)

try:
    import yaml as _yaml  # type: ignore[import-not-found]
except ImportError:  # pragma: no cover - optional dependency
    _yaml = None

_BUILTIN_EXPERTS_DIR = get_builtin_experts_dir()


def _resolve_builtin_experts_dir() -> Path:
    """Resolve bundled built-in experts directory at runtime (supports PyInstaller `_MEIPASS`)."""
    resolved = get_builtin_experts_dir()
    if resolved.is_dir():
        return resolved
    fallback = Path(__file__).resolve().parent
    return fallback if fallback.is_dir() else resolved


# ---------------------------------------------------------------------------
# Lightweight Stdlib YAML Fallback Parser & Serializer
# ---------------------------------------------------------------------------


def _parse_yaml_scalar(raw: str) -> Any:
    """Parse a YAML scalar value (bool, int, float, null, inline list, or string)."""
    val = raw.strip()
    if not val:
        return ""
    if (val.startswith('"') and val.endswith('"')) or (val.startswith("'") and val.endswith("'")):
        if len(val) >= 2:
            return val[1:-1]
    if val.startswith("[") and val.endswith("]"):
        inner = val[1:-1].strip()
        if not inner:
            return []
        return [_parse_yaml_scalar(part) for part in inner.split(",") if part.strip()]

    lower = val.lower()
    if lower in ("true", "yes", "on"):
        return True
    if lower in ("false", "no", "off"):
        return False
    if lower in ("null", "none", "~"):
        return None

    if re.fullmatch(r"-?\d+", val):
        try:
            return int(val)
        except ValueError:
            pass
    if re.fullmatch(r"-?\d+\.\d+", val):
        try:
            return float(val)
        except ValueError:
            pass
    return val


def _strip_yaml_comment(line: str) -> str:
    """Strip unquoted trailing `# ...` comments from a YAML line."""
    in_single = False
    in_double = False
    for idx, ch in enumerate(line):
        if ch == "'" and not in_double:
            in_single = not in_single
        elif ch == '"' and not in_single:
            in_double = not in_double
        elif ch == "#" and not in_single and not in_double:
            if idx == 0 or line[idx - 1].isspace():
                return line[:idx]
    return line


def _parse_yaml_fallback(text: str) -> dict[str, Any]:
    """Parse simple key-value + list/dict YAML subset without PyYAML."""
    result: dict[str, Any] = {}
    current_key: str | None = None
    current_indent = 0

    for raw_line in text.splitlines():
        cleaned = _strip_yaml_comment(raw_line).rstrip()
        if not cleaned.strip():
            continue

        indent = len(cleaned) - len(cleaned.lstrip(" "))
        stripped = cleaned.strip()

        # Block list item under current_key
        if stripped.startswith("- ") or stripped == "-":
            if current_key is not None:
                item_raw = stripped[2:].strip() if len(stripped) > 1 else ""
                existing = result.get(current_key)
                if not isinstance(existing, list):
                    existing = []
                    result[current_key] = existing
                existing.append(_parse_yaml_scalar(item_raw))
            continue

        # Nested key: value under a parent mapping
        if indent > current_indent and current_key is not None and ":" in stripped:
            sub_k, _, sub_v = stripped.partition(":")
            sub_k = sub_k.strip()
            existing = result.get(current_key)
            if not isinstance(existing, dict):
                existing = {}
                result[current_key] = existing
            existing[sub_k] = _parse_yaml_scalar(sub_v)
            continue

        if ":" in stripped:
            key, _, val = stripped.partition(":")
            key = key.strip()
            val_s = val.strip()
            current_key = key
            current_indent = indent
            if val_s == "":
                # Wait for indented block list or dict; default empty list if nothing follows
                result[key] = []
            else:
                result[key] = _parse_yaml_scalar(val_s)

    return result


def parse_expert_yaml(text: str) -> dict[str, Any]:
    """Parse `expert.yaml` text via PyYAML if installed, else stdlib fallback."""
    if _yaml is not None:
        try:
            loaded = _yaml.safe_load(text)
            if isinstance(loaded, dict):
                return loaded
            return {}
        except Exception as exc:
            logger.debug("PyYAML failed, falling back to stdlib YAML parser: %s", exc)
    return _parse_yaml_fallback(text)


def _dump_expert_yaml(data: dict[str, Any]) -> str:
    """Serialize expert pack metadata cleanly to YAML."""
    if _yaml is not None:
        return str(_yaml.safe_dump(data, sort_keys=False, allow_unicode=True))

    def _fmt_scalar(v: Any) -> str:
        if isinstance(v, bool):
            return "true" if v else "false"
        if v is None:
            return "null"
        if isinstance(v, (int, float)):
            return str(v)
        s = str(v)
        if any(ch in s for ch in (":", "#", "\n", "[", "]", "{", "}", '"')) or s.strip() != s:
            return json.dumps(s, ensure_ascii=False)
        return s

    lines: list[str] = []
    for key, val in data.items():
        if isinstance(val, list):
            if not val:
                lines.append(f"{key}: []")
            else:
                lines.append(f"{key}:")
                for item in val:
                    lines.append(f"  - {_fmt_scalar(item)}")
        elif isinstance(val, dict):
            if not val:
                lines.append(f"{key}: {{}}")
            else:
                lines.append(f"{key}:")
                for sk, sv in val.items():
                    lines.append(f"  {sk}: {_fmt_scalar(sv)}")
        else:
            lines.append(f"{key}: {_fmt_scalar(val)}")
    return "\n".join(lines) + "\n"


# ---------------------------------------------------------------------------
# General Windows 0-Token Safe Tools
# ---------------------------------------------------------------------------


def _get_general_windows_tools() -> dict[str, Callable[..., Any]]:
    """Safe 0-token filesystem & host inspection tools for the general_windows pack."""

    def list_directory(path: str = ".", limit: int = 100) -> dict[str, Any]:
        """List files and folders inside a directory path."""
        target = Path(path).expanduser()
        if not target.is_dir():
            return {"ok": False, "error": f"Directory not found: {target}"}
        entries: list[dict[str, Any]] = []
        for idx, item in enumerate(sorted(target.iterdir(), key=lambda p: (not p.is_dir(), p.name.lower()))):
            if idx >= max(1, int(limit)):
                break
            try:
                size = item.stat().st_size if item.is_file() else 0
            except OSError:
                size = 0
            entries.append(
                {
                    "name": item.name,
                    "is_dir": item.is_dir(),
                    "size_bytes": size,
                    "path": str(item),
                }
            )
        return {"ok": True, "path": str(target.resolve()), "count": len(entries), "entries": entries}

    def read_text_file(path: str, max_chars: int = 8000) -> dict[str, Any]:
        """Read a UTF-8 text file safely up to max_chars characters."""
        target = Path(path).expanduser()
        if not target.is_file():
            return {"ok": False, "error": f"File not found: {target}"}
        try:
            text = target.read_text(encoding="utf-8", errors="replace")
        except OSError as exc:
            return {"ok": False, "error": str(exc)}
        cap = max(100, int(max_chars))
        return {
            "ok": True,
            "path": str(target.resolve()),
            "truncated": len(text) > cap,
            "content": text[:cap],
        }

    def write_text_file(path: str, content: str, overwrite: bool = True) -> dict[str, Any]:
        """Write UTF-8 text to a file path atomically."""
        target = Path(path).expanduser()
        if target.exists() and not overwrite:
            return {"ok": False, "error": f"File already exists and overwrite=False: {target}"}
        target.parent.mkdir(parents=True, exist_ok=True)
        tmp = target.with_name(f"{target.name}.tmp")
        tmp.write_text(str(content), encoding="utf-8")
        os.replace(tmp, target)
        return {"ok": True, "path": str(target.resolve()), "bytes_written": len(str(content).encode("utf-8"))}

    def find_files(root: str = ".", pattern: str = "*", limit: int = 50) -> dict[str, Any]:
        """Find files matching a glob pattern recursively under root."""
        base = Path(root).expanduser()
        if not base.is_dir():
            return {"ok": False, "error": f"Directory not found: {base}"}
        matches: list[str] = []
        cap = max(1, int(limit))
        for dirpath, _dirnames, filenames in os.walk(base):
            for fname in filenames:
                if fnmatch.fnmatch(fname.lower(), pattern.lower()):
                    matches.append(str(Path(dirpath) / fname))
                    if len(matches) >= cap:
                        return {"ok": True, "root": str(base), "pattern": pattern, "matches": matches, "truncated": True}
        return {"ok": True, "root": str(base), "pattern": pattern, "matches": matches, "truncated": False}

    def get_system_info() -> dict[str, Any]:
        """Return lightweight host OS, Python version, and config directory details."""
        return {
            "ok": True,
            "platform": sys.platform,
            "os": platform.platform(),
            "python_version": platform.python_version(),
            "cwd": os.getcwd(),
            "config_dir": str(get_config_dir()),
        }

    return {
        "list_directory": list_directory,
        "read_text_file": read_text_file,
        "write_text_file": write_text_file,
        "find_files": find_files,
        "get_system_info": get_system_info,
    }


# ---------------------------------------------------------------------------
# FL Studio Script Installer
# ---------------------------------------------------------------------------


def _default_fl_user_data_dir() -> Path:
    """Locate FL Studio User Data folder on Windows (or sensible fallback)."""
    home = Path.home()
    candidates = [
        home / "Documents" / "Image-Line" / "FL Studio",
        home / "OneDrive" / "Documents" / "Image-Line" / "FL Studio",
    ]
    for cand in candidates:
        if cand.is_dir():
            return cand
    return candidates[0]


def install_fl_studio_scripts(fl_user_data_dir: str | Path | None = None) -> dict[str, Any]:
    """Copy Aether's FL Studio MIDI & Piano Roll scripts into FL Studio's User Data directory.

    Installs:
    - ``device_AetherBridge.py`` -> ``<fl_user_data_dir>/Settings/Hardware/AetherBridge/``
    - ``aether_apply.pyscript``  -> ``<fl_user_data_dir>/Settings/Piano roll scripts/Aether/``
    """
    src_dir = _resolve_builtin_experts_dir() / "fl_studio" / "fl_scripts"
    midi_src = src_dir / "device_AetherBridge.py"
    pr_src = src_dir / "aether_apply.pyscript"

    missing = [str(p) for p in (midi_src, pr_src) if not p.is_file()]
    if missing:
        return {"ok": False, "error": f"Missing bundled FL Studio script(s): {', '.join(missing)}"}

    base_dir = Path(fl_user_data_dir).expanduser() if fl_user_data_dir is not None else _default_fl_user_data_dir()
    midi_dst_dir = base_dir / "Settings" / "Hardware" / "AetherBridge"
    pr_dst_dir = base_dir / "Settings" / "Piano roll scripts" / "Aether"

    midi_dst_dir.mkdir(parents=True, exist_ok=True)
    pr_dst_dir.mkdir(parents=True, exist_ok=True)

    midi_dst = midi_dst_dir / midi_src.name
    pr_dst = pr_dst_dir / pr_src.name

    shutil.copy2(midi_src, midi_dst)
    shutil.copy2(pr_src, pr_dst)

    return {
        "ok": True,
        "fl_user_data_dir": str(base_dir),
        "midi_script_path": str(midi_dst),
        "pianoroll_script_path": str(pr_dst),
        "installed_files": [str(midi_dst), str(pr_dst)],
        "instructions": (
            "1. Open FL Studio -> Options -> MIDI Settings (F10) -> assign your virtual MIDI port "
            "(e.g. loopMIDI 'AetherBridge') to controller type 'AetherBridge (user)'.\n"
            "2. In Piano Roll (F7), use Tools -> Scripting -> Aether -> aether_apply."
        ),
    }


# ---------------------------------------------------------------------------
# ExpertRegistry (also aliased as ExpertLoader)
# ---------------------------------------------------------------------------


class ExpertRegistry:
    """Discovers, matches, extends, and executes tools for Aether Expert Packs."""

    def __init__(
        self,
        *,
        builtin_dir: Path | None = None,
        custom_dir: Path | None = None,
        experts_dir: Path | None = None,
        disabled_ids: list[str] | None = None,
    ) -> None:
        self._builtin_dir = Path(experts_dir or builtin_dir or _resolve_builtin_experts_dir())
        self._custom_dir = Path(custom_dir) if custom_dir is not None else (get_config_dir() / "experts")
        self._disabled_ids: set[str] = {str(x).strip() for x in (disabled_ids or []) if str(x).strip()}
        self._packs: dict[str, ExpertPackInfo] = {}
        self._always_match_ids: set[str] = set()
        self._tools_cache: dict[str, dict[str, Callable[..., Any]]] = {}

    def _load_pack_from_dir(self, pack_dir: Path) -> ExpertPackInfo | None:
        yaml_path = pack_dir / "expert.yaml"
        json_path = pack_dir / "manifest.json"
        meta: dict[str, Any] = {}

        if yaml_path.is_file():
            try:
                meta = parse_expert_yaml(yaml_path.read_text(encoding="utf-8"))
            except Exception as exc:
                logger.warning("Failed to parse %s: %s", yaml_path, exc)
                return None
        elif json_path.is_file():
            try:
                raw = json.loads(json_path.read_text(encoding="utf-8"))
                meta = raw if isinstance(raw, dict) else {}
            except Exception as exc:
                logger.warning("Failed to parse %s: %s", json_path, exc)
                return None
        else:
            return None

        pack_id = str(meta.get("id") or pack_dir.name).strip()
        if not pack_id:
            return None

        knowledge_text = str(meta.get("knowledge_text") or "")
        knowledge_path = pack_dir / "knowledge.md"
        if knowledge_path.is_file():
            try:
                knowledge_text = knowledge_path.read_text(encoding="utf-8").strip()
            except OSError:
                pass

        auditor_rubric = str(meta.get("auditor_rubric") or "")
        rubric_path = pack_dir / "auditor_rubric.md"
        if rubric_path.is_file():
            try:
                auditor_rubric = rubric_path.read_text(encoding="utf-8").strip()
            except OSError:
                pass

        shortcuts: dict[str, str] = {}
        if isinstance(meta.get("shortcuts"), dict):
            shortcuts.update({str(k): str(v) for k, v in meta["shortcuts"].items()})
        shortcuts_path = pack_dir / "shortcuts.json"
        if shortcuts_path.is_file():
            try:
                raw_sc = json.loads(shortcuts_path.read_text(encoding="utf-8"))
                if isinstance(raw_sc, dict):
                    shortcuts.update({str(k): str(v) for k, v in raw_sc.items()})
            except Exception as exc:
                logger.debug("Failed to parse %s: %s", shortcuts_path, exc)

        def _str_list(val: Any) -> list[str]:
            if isinstance(val, list):
                return [str(x).strip() for x in val if str(x).strip()]
            if isinstance(val, str) and val.strip():
                return [val.strip()]
            return []

        if bool(meta.get("always_match", False)):
            self._always_match_ids.add(pack_id)
        else:
            self._always_match_ids.discard(pack_id)

        tools_module = meta.get("tools_module")
        if tools_module is not None:
            tools_module = str(tools_module).strip() or None

        return ExpertPackInfo(
            id=pack_id,
            name=str(meta.get("name") or pack_id.replace("_", " ").title()),
            description=str(meta.get("description") or ""),
            process_matchers=_str_list(meta.get("process_matchers")),
            window_matchers=_str_list(meta.get("window_matchers")),
            prompt_keywords=_str_list(meta.get("prompt_keywords")),
            enabled=(pack_id not in self._disabled_ids) and bool(meta.get("enabled", True)),
            path=str(pack_dir.resolve()),
            shortcuts=shortcuts,
            knowledge_text=knowledge_text,
            auditor_rubric=auditor_rubric,
            tools_module=tools_module,
        )

    def load_all(self) -> list[ExpertPackInfo]:
        """Discover and load all built-in and user custom expert packs."""
        self._packs.clear()
        self._always_match_ids.clear()
        self._tools_cache.clear()

        search_roots = [self._builtin_dir]
        if self._custom_dir != self._builtin_dir:
            search_roots.append(self._custom_dir)

        for root in search_roots:
            if not root.is_dir():
                continue
            for entry in sorted(root.iterdir(), key=lambda p: p.name.lower()):
                if not entry.is_dir() or entry.name.startswith((".", "_")):
                    continue
                pack = self._load_pack_from_dir(entry)
                if pack is not None:
                    self._packs[pack.id] = pack

        return self.list_experts()

    # Compatibility alias per ARCHITECTURE.md
    discover = load_all

    def _ensure_loaded(self) -> None:
        if not self._packs:
            self.load_all()

    def list_experts(self) -> list[ExpertPackInfo]:
        """Return all discovered expert packs."""
        self._ensure_loaded()
        return list(self._packs.values())

    def get_expert(self, expert_id: str) -> ExpertPackInfo | None:
        """Look up a single ExpertPackInfo by ID."""
        self._ensure_loaded()
        return self._packs.get(str(expert_id).strip())

    # Compatibility alias per ARCHITECTURE.md
    get = get_expert

    def set_enabled(self, expert_id: str, enabled: bool) -> None:
        """Enable or disable an expert pack in memory."""
        self._ensure_loaded()
        eid = str(expert_id).strip()
        if enabled:
            self._disabled_ids.discard(eid)
        else:
            self._disabled_ids.add(eid)
        pack = self._packs.get(eid)
        if pack is not None:
            pack.enabled = bool(enabled)

    def match_experts(
        self,
        prompt: str = "",
        process_name: str = "",
        window_title: str = "",
        disabled_ids: list[str] | set[str] | None = None,
    ) -> list[ExpertPackInfo]:
        """Soft contextual matching across active process, window title, and prompt keywords.

        Never enforces rigid restrictions: ranks relevant packs highest while keeping
        ``always_match`` baseline packs (such as ``general_windows``) available when enabled.
        """
        self._ensure_loaded()
        disabled = set(self._disabled_ids)
        if disabled_ids:
            disabled.update(str(x).strip() for x in disabled_ids if str(x).strip())

        prompt_l = str(prompt or "").lower()
        proc_l = str(process_name or "").strip().lower()
        win_l = str(window_title or "").strip().lower()

        scored: list[tuple[int, str, ExpertPackInfo]] = []
        for pack in self._packs.values():
            if not pack.enabled or pack.id in disabled:
                continue

            score = 0

            # 1. Process name match (strongest live foreground signal)
            if proc_l:
                for matcher in pack.process_matchers:
                    m_l = matcher.lower()
                    if proc_l == m_l or proc_l.endswith(f"\\{m_l}") or proc_l.endswith(f"/{m_l}"):
                        score += 100
                        break
                    if m_l and m_l in proc_l:
                        score += 75
                        break

            # 2. Window title match
            if win_l:
                for matcher in pack.window_matchers:
                    if matcher.lower() in win_l:
                        score += 60
                        break

            # 3. Soft prompt keyword scoring (word-boundary safe for short tokens)
            if prompt_l:
                kw_hits = 0
                for kw in pack.prompt_keywords:
                    k_l = kw.lower().strip()
                    if not k_l:
                        continue
                    if " " in k_l or "-" in k_l or len(k_l) >= 6:
                        matched = k_l in prompt_l
                    else:
                        matched = re.search(rf"(?<!\w){re.escape(k_l)}(?!\w)", prompt_l) is not None
                    if matched:
                        kw_hits += 1
                score += min(90, kw_hits * 18)

            # 4. Always-match baseline packs (e.g. general_windows)
            if pack.id in self._always_match_ids:
                score += 5

            if score > 0:
                scored.append((score, pack.id, pack))

        scored.sort(key=lambda item: (-item[0], item[1]))
        return [item[2] for item in scored]

    # Compatibility alias per ARCHITECTURE.md
    match = match_experts

    def get_tools_for_expert(self, expert_id: str) -> dict[str, Callable[..., Any]]:
        """Return callable tool map `{tool_name: callable}` for a specific expert pack."""
        self._ensure_loaded()
        eid = str(expert_id).strip()
        if eid in self._tools_cache:
            return dict(self._tools_cache[eid])

        tools: dict[str, Callable[..., Any]] = {}
        if eid == "fl_studio":
            from aether.experts.fl_studio import get_fl_studio_tools

            tools = get_fl_studio_tools()
        elif eid == "general_windows":
            tools = _get_general_windows_tools()
        else:
            pack = self._packs.get(eid)
            if pack and pack.tools_module:
                try:
                    mod = importlib.import_module(pack.tools_module)
                    raw_tools = getattr(mod, "TOOLS", None)
                    if isinstance(raw_tools, dict):
                        tools = {str(k): v for k, v in raw_tools.items() if callable(v)}
                except Exception as exc:
                    logger.warning("Failed to import tools_module '%s': %s", pack.tools_module, exc)

        self._tools_cache[eid] = tools
        return dict(tools)

    def get_all_tools(self, expert_ids: list[str] | None = None) -> dict[str, Callable[..., Any]]:
        """Return merged callable tools across the requested (or all enabled) experts."""
        self._ensure_loaded()
        if expert_ids is None:
            ids = [p.id for p in self._packs.values() if p.enabled and p.id not in self._disabled_ids]
        else:
            ids = list(expert_ids)

        combined: dict[str, Callable[..., Any]] = {}
        for eid in ids:
            combined.update(self.get_tools_for_expert(eid))
        return combined

    def get_tool(self, tool_name: str) -> Callable[..., Any] | None:
        """Look up a single callable tool by name across enabled experts."""
        return self.get_all_tools().get(str(tool_name).strip())

    def list_tools(self, expert_ids: list[str] | None = None) -> dict[str, str]:
        """Return `{tool_name: signature_and_summary}` catalog for LLM prompt injection."""
        tools = self.get_all_tools(expert_ids=expert_ids)
        catalog: dict[str, str] = {}
        for name, fn in tools.items():
            try:
                sig = str(inspect.signature(fn))
            except (ValueError, TypeError):
                sig = "()"
            doc_first = (inspect.getdoc(fn) or "Expert tool").splitlines()[0].strip()
            catalog[name] = f"{name}{sig} — {doc_first}"
        return catalog

    async def execute_tool(self, tool_name: str, args: dict[str, Any] | None = None) -> dict[str, Any]:
        """Execute a registered sync or async expert tool and normalize its dict result."""
        fn = self.get_tool(tool_name)
        if fn is None:
            return {"ok": False, "error": f"Unknown expert tool '{tool_name}'."}
        try:
            res = fn(**(args or {}))
            if inspect.isawaitable(res):
                res = await res
            return res if isinstance(res, dict) else {"ok": True, "result": res}
        except Exception as exc:
            return {"ok": False, "error": f"{type(exc).__name__}: {exc}"}

    def create_custom_expert(
        self,
        name: str | dict[str, Any],
        description: str = "",
        process_matchers: list[str] | None = None,
        prompt_keywords: list[str] | None = None,
        knowledge_md: str = "",
        shortcuts: dict[str, str] | None = None,
        auditor_rubric: str = "",
        window_matchers: list[str] | None = None,
        expert_id: str | None = None,
    ) -> ExpertPackInfo:
        """Create and persist a user custom expert pack under `get_config_dir() / 'experts'`."""
        # Also accept a single SettingsDialog payload dict cleanly.
        if isinstance(name, dict):
            payload = name
            expert_id = payload.get("id") or expert_id
            name = str(payload.get("name") or "Custom Expert")
            description = str(payload.get("description") or "")
            process_matchers = list(payload.get("process_matchers") or [])
            window_matchers = list(payload.get("window_matchers") or [])
            prompt_keywords = list(payload.get("prompt_keywords") or [])
            knowledge_md = str(payload.get("knowledge_md") or payload.get("knowledge_text") or "")
            shortcuts = dict(payload.get("shortcuts") or {})
            auditor_rubric = str(payload.get("auditor_rubric") or "")

        clean_name = str(name).strip()
        if not clean_name:
            raise ValueError("Expert pack name must be non-empty.")

        slug = str(expert_id or "").strip() or re.sub(r"[^a-z0-9]+", "_", clean_name.lower()).strip("_")
        if not slug:
            slug = "custom_expert"

        pack_dir = self._custom_dir / slug
        pack_dir.mkdir(parents=True, exist_ok=True)

        yaml_meta = {
            "id": slug,
            "name": clean_name,
            "description": str(description or ""),
            "process_matchers": [str(x).strip() for x in (process_matchers or []) if str(x).strip()],
            "window_matchers": [str(x).strip() for x in (window_matchers or []) if str(x).strip()],
            "prompt_keywords": [str(x).strip() for x in (prompt_keywords or []) if str(x).strip()],
        }
        (pack_dir / "expert.yaml").write_text(_dump_expert_yaml(yaml_meta), encoding="utf-8")
        (pack_dir / "knowledge.md").write_text(str(knowledge_md or ""), encoding="utf-8")
        (pack_dir / "shortcuts.json").write_text(
            json.dumps(dict(shortcuts or {}), indent=2, ensure_ascii=False) + "\n",
            encoding="utf-8",
        )
        (pack_dir / "auditor_rubric.md").write_text(str(auditor_rubric or ""), encoding="utf-8")

        self.load_all()
        loaded = self.get_expert(slug)
        if loaded is None:
            raise RuntimeError(f"Failed to reload newly created expert pack '{slug}'.")
        return loaded

    def install_fl_studio_scripts(self, fl_user_data_dir: str | Path | None = None) -> dict[str, Any]:
        """Install Aether's FL Studio MIDI & Piano Roll scripts into FL Studio's User Data dir."""
        return install_fl_studio_scripts(fl_user_data_dir=fl_user_data_dir)


# Alias requested by specification
ExpertLoader = ExpertRegistry

__all__ = [
    "ExpertLoader",
    "ExpertRegistry",
    "install_fl_studio_scripts",
    "parse_expert_yaml",
]
