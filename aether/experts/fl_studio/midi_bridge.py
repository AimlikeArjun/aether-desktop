"""FL Studio 0-token MIDI & Atomic JSON Dropbox RPC Bridge.

Communicates with ``device_AetherBridge.py`` inside FL Studio via:
1. Virtual MIDI port (``AetherBridge`` / ``loopMIDI``) using ``mido`` + ``python-rtmidi``
   when installed and available on the host.
2. Atomic JSON dropbox RPC (``aether_fl_rpc.json`` -> ``aether_fl_rpc_resp.json``)
   which works even without a virtual MIDI driver because ``device_AetherBridge.py``
   polls the dropbox on ``OnIdle()`` and also responds immediately to CC 119 = 127.

Gracefully degrades to an offline/mock-safe mode on headless Linux/CI or when
FL Studio is not running—never raises on missing MIDI libraries or ports.
"""

from __future__ import annotations

import json
import logging
import os
import shutil
import tempfile
import time
from pathlib import Path
from typing import Any
from uuid import uuid4

logger = logging.getLogger(__name__)

try:
    import mido  # type: ignore[import-not-found]
except ImportError:  # pragma: no cover - optional dependency
    mido = None

CC_TRANSPORT = 110
CC_SELECT_PATTERN = 111
CC_TEMPO_COARSE = 112
CC_FOCUS_WINDOW = 113
CC_MASTER_VOLUME = 114
CC_DOORBELL = 119

RPC_REQUEST_FILENAME = "aether_fl_rpc.json"
RPC_RESPONSE_FILENAME = "aether_fl_rpc_resp.json"
RPC_HEARTBEAT_FILENAME = "aether_fl_heartbeat.json"
PIANOROLL_SCORE_FILENAME = "aether_pianoroll_score.json"

DEFAULT_PORT_HINTS: tuple[str, ...] = (
    "AetherBridge",
    "Aether MIDI",
    "loopMIDI",
)


def get_fl_rpc_dir(rpc_dir: str | Path | None = None) -> Path:
    """Resolve the shared RPC dropbox directory matching FL Studio scripts."""
    if rpc_dir is not None:
        path = Path(rpc_dir).expanduser()
        path.mkdir(parents=True, exist_ok=True)
        return path

    for env_key in ("AETHER_FL_RPC_DIR", "TEMP", "TMP"):
        raw = os.environ.get(env_key, "").strip()
        if raw and os.path.isdir(raw):
            return Path(raw)

    return Path(tempfile.gettempdir())


def _atomic_write_json(path: Path, payload: dict[str, Any]) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    tmp_path = path.with_name(f"{path.name}.{uuid4().hex[:6]}.tmp")
    tmp_path.write_text(
        json.dumps(payload, indent=2, ensure_ascii=False),
        encoding="utf-8",
    )
    os.replace(tmp_path, path)


class FLStudioMidiBridge:
    """0-token FL Studio bridge combining virtual MIDI CC and atomic JSON RPC."""

    def __init__(
        self,
        *,
        port_name: str | None = None,
        rpc_dir: str | Path | None = None,
        auto_connect: bool = True,
        rpc_timeout_s: float = 0.35,
    ) -> None:
        self._port_hint = port_name
        self._rpc_dir = get_fl_rpc_dir(rpc_dir)
        self._rpc_timeout_s = max(0.02, float(rpc_timeout_s))
        self._midi_out: Any = None
        self._connected_port_name: str = ""
        self._mock_mode: bool = True
        self.command_history: list[dict[str, Any]] = []

        if auto_connect:
            self.connect(port_name)

    @property
    def rpc_dir(self) -> Path:
        return self._rpc_dir

    @property
    def request_path(self) -> Path:
        return self._rpc_dir / RPC_REQUEST_FILENAME

    @property
    def response_path(self) -> Path:
        return self._rpc_dir / RPC_RESPONSE_FILENAME

    @property
    def heartbeat_path(self) -> Path:
        return self._rpc_dir / RPC_HEARTBEAT_FILENAME

    @property
    def pianoroll_score_path(self) -> Path:
        return self._rpc_dir / PIANOROLL_SCORE_FILENAME

    @property
    def connected_port_name(self) -> str:
        return self._connected_port_name

    @property
    def is_mock_mode(self) -> bool:
        return self._mock_mode

    def is_connected(self) -> bool:
        """Return True when a live virtual MIDI output port is open."""
        return self._midi_out is not None and not self._mock_mode

    @staticmethod
    def list_midi_ports() -> list[str]:
        """Return available MIDI output port names (empty list if mido unavailable)."""
        if mido is None:
            return []
        try:
            return list(mido.get_output_names())
        except Exception as exc:
            logger.debug("MIDI port enumeration failed: %s", exc)
            return []

    def connect(self, port_name: str | None = None) -> bool:
        """Attempt to open the virtual MIDI port; fall back gracefully to dropbox/mock."""
        self.close()
        if mido is None:
            self._mock_mode = True
            return False

        ports = self.list_midi_ports()
        if not ports:
            self._mock_mode = True
            return False

        hints: list[str] = []
        if port_name:
            hints.append(port_name)
        elif self._port_hint:
            hints.append(self._port_hint)
        hints.extend(DEFAULT_PORT_HINTS)

        chosen: str | None = None
        for hint in hints:
            hint_lower = hint.lower()
            for candidate in ports:
                if hint_lower in candidate.lower():
                    chosen = candidate
                    break
            if chosen:
                break

        if not chosen:
            self._mock_mode = True
            return False

        try:
            self._midi_out = mido.open_output(chosen)
            self._connected_port_name = chosen
            self._mock_mode = False
            logger.info("Connected FLStudioMidiBridge to MIDI port '%s'.", chosen)
            return True
        except Exception as exc:
            logger.debug("Could not open MIDI port '%s': %s", chosen, exc)
            self._midi_out = None
            self._connected_port_name = ""
            self._mock_mode = True
            return False

    def close(self) -> None:
        """Close any open MIDI output port."""
        if self._midi_out is not None:
            try:
                self._midi_out.close()
            except Exception:
                pass
        self._midi_out = None
        self._connected_port_name = ""
        self._mock_mode = True

    def _is_heartbeat_fresh(self, max_age_s: float = 6.0) -> tuple[bool, dict[str, Any]]:
        if not self.heartbeat_path.is_file():
            return False, {}
        try:
            data = json.loads(self.heartbeat_path.read_text(encoding="utf-8"))
            ts = float(data.get("timestamp", 0.0))
            return (time.time() - ts) <= max_age_s, data
        except Exception:
            return False, {}

    def send_cc(self, control: int, value: int, channel: int = 0) -> dict[str, Any]:
        """Send a raw MIDI Control Change (CC) message to FL Studio."""
        cc = max(0, min(127, int(control)))
        val = max(0, min(127, int(value)))
        ch = max(0, min(15, int(channel)))

        record = {
            "type": "cc",
            "control": cc,
            "value": val,
            "channel": ch,
            "timestamp": time.time(),
            "sent_via_midi": False,
        }

        if self._midi_out is not None and mido is not None:
            try:
                msg = mido.Message("control_change", channel=ch, control=cc, value=val)
                self._midi_out.send(msg)
                record["sent_via_midi"] = True
            except Exception as exc:
                logger.debug("Failed to send MIDI CC %d=%d: %s", cc, val, exc)
                record["error"] = str(exc)

        self.command_history.append(record)
        return {
            "ok": True,
            "control": cc,
            "value": val,
            "channel": ch,
            "mode": "midi" if record["sent_via_midi"] else "offline_mock",
        }

    def send_rpc(
        self,
        command: str,
        params: dict[str, Any] | None = None,
        *,
        wait_response: bool = True,
        timeout_s: float | None = None,
    ) -> dict[str, Any]:
        """Dispatch an atomic JSON dropbox RPC command to ``device_AetherBridge.py``."""
        req_id = uuid4().hex[:12]
        payload = {
            "request_id": req_id,
            "command": str(command).strip(),
            "params": dict(params or {}),
            "timestamp": time.time(),
        }
        _atomic_write_json(self.request_path, payload)

        # Ring MIDI doorbell if virtual MIDI port is connected for <5ms execution.
        midi_doorbell_sent = False
        if self.is_connected() and mido is not None:
            try:
                self._midi_out.send(
                    mido.Message("control_change", channel=0, control=CC_DOORBELL, value=127)
                )
                midi_doorbell_sent = True
            except Exception as exc:
                logger.debug("MIDI doorbell CC send failed: %s", exc)

        self.command_history.append(
            {
                "type": "rpc",
                "request_id": req_id,
                "command": payload["command"],
                "params": payload["params"],
                "timestamp": payload["timestamp"],
                "midi_doorbell": midi_doorbell_sent,
            }
        )

        # Wait briefly for a live FL Studio response only when bridge appears active.
        hb_alive, _ = self._is_heartbeat_fresh()
        effective_timeout = timeout_s
        if effective_timeout is None:
            effective_timeout = self._rpc_timeout_s if (midi_doorbell_sent or hb_alive) else 0.02

        if wait_response and effective_timeout > 0:
            deadline = time.monotonic() + effective_timeout
            while time.monotonic() < deadline:
                if self.response_path.is_file():
                    try:
                        resp = json.loads(self.response_path.read_text(encoding="utf-8"))
                        if isinstance(resp, dict) and resp.get("request_id") == req_id:
                            return {
                                "ok": bool(resp.get("ok", True)),
                                "mode": "midi+rpc" if midi_doorbell_sent else "rpc_live",
                                "request_id": req_id,
                                "command": payload["command"],
                                "response": resp.get("result", resp),
                            }
                    except Exception:
                        pass
                time.sleep(0.01)

        return {
            "ok": True,
            "mode": "midi+rpc_queued" if midi_doorbell_sent else "dropbox_queued",
            "bridge_live": bool(midi_doorbell_sent or hb_alive),
            "request_id": req_id,
            "command": payload["command"],
            "params": payload["params"],
            "request_path": str(self.request_path),
        }

    # -----------------------------------------------------------------------
    # High-Level FL Studio Control Helpers
    # -----------------------------------------------------------------------

    def set_tempo(self, bpm: float) -> dict[str, Any]:
        """Set FL Studio project tempo (BPM)."""
        clamped = max(10.0, min(522.0, float(bpm)))
        return self.send_rpc("set_tempo", {"bpm": clamped})

    def play(self) -> dict[str, Any]:
        """Start FL Studio transport playback."""
        return self.send_rpc("play", {})

    def stop(self) -> dict[str, Any]:
        """Stop FL Studio transport playback."""
        return self.send_rpc("stop", {})

    def select_pattern(self, pattern: int, name: str | None = None) -> dict[str, Any]:
        """Select (and optionally rename) an FL Studio pattern (1..999)."""
        params: dict[str, Any] = {"pattern": max(1, min(999, int(pattern)))}
        if name:
            params["name"] = str(name)
        return self.send_rpc("select_pattern", params)

    def set_mixer_volume(self, track: int, volume: float) -> dict[str, Any]:
        """Set Mixer track volume (0.0..1.0; 0.8 = 0.0 dB in FL Studio)."""
        return self.send_rpc(
            "set_mixer_volume",
            {
                "track": max(0, min(125, int(track))),
                "volume": max(0.0, min(1.0, float(volume))),
            },
        )

    def mute_track(self, track: int, muted: bool = True) -> dict[str, Any]:
        """Mute or unmute an FL Studio Mixer track."""
        return self.send_rpc(
            "mute_track",
            {"track": max(0, min(125, int(track))), "muted": bool(muted)},
        )

    def route_channel(self, channel: int, mixer_track: int) -> dict[str, Any]:
        """Route a Channel Rack instrument (0-indexed) to a Mixer insert track."""
        return self.send_rpc(
            "route_channel",
            {
                "channel": max(0, int(channel)),
                "mixer_track": max(0, min(125, int(mixer_track))),
            },
        )

    def focus_window(self, window: str) -> dict[str, Any]:
        """Focus an FL Studio window (mixer, channels, playlist, pianoroll, browser)."""
        return self.send_rpc("focus_window", {"window": str(window)})

    def stage_pianoroll_score(
        self,
        score_path: str | Path | None = None,
        payload: dict[str, Any] | None = None,
    ) -> dict[str, Any]:
        """Stage a beat_engine JSON score at ``aether_pianoroll_score.json`` for ``aether_apply.pyscript``."""
        target = self.pianoroll_score_path
        target.parent.mkdir(parents=True, exist_ok=True)

        if payload is not None:
            _atomic_write_json(target, payload)
            note_count = len(payload.get("notes", [])) if isinstance(payload.get("notes"), list) else 0
            return {
                "ok": True,
                "staged_path": str(target),
                "note_count": note_count,
                "next_step": "Open FL Studio Piano Roll (F7) -> Tools -> Scripting -> Aether -> aether_apply",
            }

        if score_path is not None:
            src = Path(score_path).expanduser()
            if not src.is_file():
                return {"ok": False, "error": f"Score JSON file not found: {src}"}
            if src.resolve() != target.resolve():
                tmp = target.with_name(f"{target.name}.{uuid4().hex[:6]}.tmp")
                shutil.copy2(src, tmp)
                os.replace(tmp, target)
            try:
                loaded = json.loads(target.read_text(encoding="utf-8"))
                note_count = len(loaded.get("notes", [])) if isinstance(loaded.get("notes"), list) else 0
            except Exception:
                note_count = 0
            return {
                "ok": True,
                "staged_path": str(target),
                "source_path": str(src),
                "note_count": note_count,
                "next_step": "Open FL Studio Piano Roll (F7) -> Tools -> Scripting -> Aether -> aether_apply",
            }

        return {"ok": False, "error": "Provide either score_path or payload to stage."}

    def get_status(self) -> dict[str, Any]:
        """Return bridge connectivity, virtual MIDI ports, and live FL heartbeat status."""
        hb_alive, hb_data = self._is_heartbeat_fresh()
        ports = self.list_midi_ports()
        rpc_probe: dict[str, Any] | None = None
        if self.is_connected() or hb_alive:
            rpc_probe = self.send_rpc("get_status", {}, wait_response=True)

        return {
            "ok": True,
            "mido_available": mido is not None,
            "midi_connected": self.is_connected(),
            "connected_port": self._connected_port_name,
            "available_ports": ports,
            "dropbox_dir": str(self._rpc_dir),
            "heartbeat_alive": hb_alive,
            "fl_status": (
                rpc_probe.get("response")
                if isinstance(rpc_probe, dict) and "response" in rpc_probe
                else hb_data.get("status", {})
            ),
            "mode": (
                "midi+rpc"
                if self.is_connected()
                else ("rpc_live" if hb_alive else "offline_dropbox")
            ),
        }


__all__ = [
    "CC_DOORBELL",
    "CC_FOCUS_WINDOW",
    "CC_MASTER_VOLUME",
    "CC_SELECT_PATTERN",
    "CC_TEMPO_COARSE",
    "CC_TRANSPORT",
    "FLStudioMidiBridge",
    "get_fl_rpc_dir",
]
