"""FL Studio Producer Expert Pack — 0-token MIDI Bridge, Beat Engine & DSP Auditor."""

from __future__ import annotations

from pathlib import Path
from typing import Any, Callable

from aether.experts.fl_studio.audio_auditor import FLAudioAuditor
from aether.experts.fl_studio.beat_engine import (
    generate_808_bass_midi,
    generate_chord_progression_midi,
    generate_drum_pattern_midi,
    generate_full_beat_bundle,
    generate_melody_midi,
)
from aether.experts.fl_studio.midi_bridge import FLStudioMidiBridge

_DEFAULT_BRIDGE: FLStudioMidiBridge | None = None
_DEFAULT_AUDITOR: FLAudioAuditor | None = None


def _get_bridge() -> FLStudioMidiBridge:
    global _DEFAULT_BRIDGE
    if _DEFAULT_BRIDGE is None:
        _DEFAULT_BRIDGE = FLStudioMidiBridge(auto_connect=True)
    return _DEFAULT_BRIDGE


def _get_auditor() -> FLAudioAuditor:
    global _DEFAULT_AUDITOR
    if _DEFAULT_AUDITOR is None:
        _DEFAULT_AUDITOR = FLAudioAuditor()
    return _DEFAULT_AUDITOR


def get_fl_studio_tools(
    bridge: FLStudioMidiBridge | None = None,
    auditor: FLAudioAuditor | None = None,
) -> dict[str, Callable[..., Any]]:
    """Return the dictionary of 0-token callable tools for the FL Studio expert pack."""

    def _br() -> FLStudioMidiBridge:
        return bridge if bridge is not None else _get_bridge()

    def _aud() -> FLAudioAuditor:
        return auditor if auditor is not None else _get_auditor()

    def fl_check_bridge() -> dict[str, Any]:
        """Check FL Studio AetherBridge MIDI port and JSON dropbox RPC connectivity."""
        return _br().get_status()

    def fl_set_tempo(bpm: float) -> dict[str, Any]:
        """Set FL Studio project tempo (BPM) via 0-token AetherBridge RPC."""
        return _br().set_tempo(bpm)

    def fl_play() -> dict[str, Any]:
        """Start FL Studio playback via AetherBridge RPC."""
        return _br().play()

    def fl_stop() -> dict[str, Any]:
        """Stop FL Studio playback via AetherBridge RPC."""
        return _br().stop()

    def fl_select_pattern(pattern: int, name: str | None = None) -> dict[str, Any]:
        """Select (and optionally rename) an FL Studio pattern by index (1..999)."""
        return _br().select_pattern(pattern, name=name)

    def fl_set_mixer_volume(track: int, volume: float) -> dict[str, Any]:
        """Set FL Studio Mixer track volume (0.0..1.0; 0.8 equals 0.0 dB)."""
        return _br().set_mixer_volume(track, volume)

    def fl_mute_track(track: int, muted: bool = True) -> dict[str, Any]:
        """Mute or unmute an FL Studio Mixer track."""
        return _br().mute_track(track, muted=muted)

    def fl_route_channel(channel: int, mixer_track: int) -> dict[str, Any]:
        """Route a Channel Rack instrument (0-indexed) to a Mixer insert track."""
        return _br().route_channel(channel, mixer_track)

    def fl_send_cc(control: int, value: int, channel: int = 0) -> dict[str, Any]:
        """Send a raw MIDI Control Change message to AetherBridge."""
        return _br().send_cc(control, value, channel=channel)

    def fl_send_rpc(command: str, params: dict[str, Any] | None = None) -> dict[str, Any]:
        """Send an arbitrary atomic JSON dropbox RPC command to device_AetherBridge.py."""
        return _br().send_rpc(command, params or {})

    def fl_focus_window(window: str = "pianoroll") -> dict[str, Any]:
        """Focus an FL Studio window (mixer, channels, playlist, pianoroll, browser)."""
        return _br().focus_window(window)

    def fl_trigger_pianoroll_apply(
        score_path: str | None = None,
        payload: dict[str, Any] | None = None,
    ) -> dict[str, Any]:
        """Stage a beat_engine Piano Roll JSON score for aether_apply.pyscript."""
        return _br().stage_pianoroll_score(score_path=score_path, payload=payload)

    def fl_audit_audio(
        genre: str = "trap",
        duration_s: float = 2.5,
        process_name: str = "FL64.exe",
    ) -> dict[str, Any]:
        """Capture FL Studio playback via WASAPI loopback and compute 0-token DSP mix audit."""
        return _aud().audit_to_tool_result(
            genre=genre,
            duration_s=duration_s,
            process_name=process_name,
        )

    def fl_install_scripts(fl_user_data_dir: str | Path | None = None) -> dict[str, Any]:
        """Install device_AetherBridge.py and aether_apply.pyscript into FL Studio User Data."""
        from aether.experts.loader import install_fl_studio_scripts

        return install_fl_studio_scripts(fl_user_data_dir=fl_user_data_dir)

    return {
        # Beat engine (scale-locked MIDI + Piano Roll JSON)
        "generate_drum_pattern_midi": generate_drum_pattern_midi,
        "generate_chord_progression_midi": generate_chord_progression_midi,
        "generate_melody_midi": generate_melody_midi,
        "generate_808_bass_midi": generate_808_bass_midi,
        "generate_full_beat_bundle": generate_full_beat_bundle,
        # MIDI / JSON Dropbox RPC bridge
        "fl_check_bridge": fl_check_bridge,
        "fl_set_tempo": fl_set_tempo,
        "fl_play": fl_play,
        "fl_stop": fl_stop,
        "fl_select_pattern": fl_select_pattern,
        "fl_set_mixer_volume": fl_set_mixer_volume,
        "fl_mute_track": fl_mute_track,
        "fl_route_channel": fl_route_channel,
        "fl_send_cc": fl_send_cc,
        "fl_send_rpc": fl_send_rpc,
        "fl_focus_window": fl_focus_window,
        "fl_trigger_pianoroll_apply": fl_trigger_pianoroll_apply,
        # Audio DSP auditor & script installer
        "fl_audit_audio": fl_audit_audio,
        "fl_install_scripts": fl_install_scripts,
    }


TOOLS: dict[str, Callable[..., Any]] = get_fl_studio_tools()

__all__ = [
    "TOOLS",
    "FLAudioAuditor",
    "FLStudioMidiBridge",
    "generate_808_bass_midi",
    "generate_chord_progression_midi",
    "generate_drum_pattern_midi",
    "generate_full_beat_bundle",
    "generate_melody_midi",
    "get_fl_studio_tools",
]
