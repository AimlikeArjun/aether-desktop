"""Pluggable Expert Packs for Aether (FL Studio Producer, General Windows, Custom Packs)."""

from __future__ import annotations

from aether.experts.fl_studio import (
    FLAudioAuditor,
    FLStudioMidiBridge,
    generate_808_bass_midi,
    generate_chord_progression_midi,
    generate_drum_pattern_midi,
    generate_full_beat_bundle,
    generate_melody_midi,
    get_fl_studio_tools,
)
from aether.experts.loader import (
    ExpertLoader,
    ExpertRegistry,
    install_fl_studio_scripts,
    parse_expert_yaml,
)

__all__ = [
    "ExpertLoader",
    "ExpertRegistry",
    "FLAudioAuditor",
    "FLStudioMidiBridge",
    "generate_808_bass_midi",
    "generate_chord_progression_midi",
    "generate_drum_pattern_midi",
    "generate_full_beat_bundle",
    "generate_melody_midi",
    "get_fl_studio_tools",
    "install_fl_studio_scripts",
    "parse_expert_yaml",
]
