"""Scale-locked programmatic MIDI & FL Studio Piano Roll JSON Beat Engine.

Generates musical, quantized-yet-humanized stems for:
- Scales: ``minor``, ``major``, ``harmonic_minor``, ``phrygian``, ``dorian``
- Genres: ``trap``, ``drill``, ``boombap``, ``lofi``, ``house``, ``synthwave``

Every generator writes:
1. A valid Standard MIDI File (``.mid``) using a zero-dependency pure-Python
   SMF Type 0/1 writer (also compatible with ``mido`` when present).
2. A Piano Roll JSON payload (``.json``) matching the exact schema read by
   ``aether/experts/fl_studio/fl_scripts/aether_apply.pyscript`` (``ppq=96``,
   ``number``, ``time``, ``length``, ``velocity`` in ``0.0..1.0``, ``pan``,
   ``color``, optional ``slide`` / ``porta``).
"""

from __future__ import annotations

import json
import os
import random
import struct
import tempfile
from dataclasses import dataclass
from pathlib import Path
from typing import Any

try:
    import mido  # type: ignore[import-not-found]
except ImportError:  # pragma: no cover - optional dependency
    mido = None

# ---------------------------------------------------------------------------
# Music Theory Constants
# ---------------------------------------------------------------------------

DEFAULT_PPQ = 96
STEPS_PER_BAR = 16
TICKS_PER_STEP = DEFAULT_PPQ // 4  # 24 ticks per 1/16 note
TICKS_PER_BAR = TICKS_PER_STEP * STEPS_PER_BAR  # 384 ticks per 4/4 bar

NOTE_TO_SEMITONE: dict[str, int] = {
    "C": 0,
    "B#": 0,
    "C#": 1,
    "DB": 1,
    "D": 2,
    "D#": 3,
    "EB": 3,
    "E": 4,
    "FB": 4,
    "F": 5,
    "E#": 5,
    "F#": 6,
    "GB": 6,
    "G": 7,
    "G#": 8,
    "AB": 8,
    "A": 9,
    "A#": 10,
    "BB": 10,
    "B": 11,
    "CB": 11,
}

SEMITONE_TO_NAME: tuple[str, ...] = (
    "C", "C#", "D", "D#", "E", "F", "F#", "G", "G#", "A", "A#", "B"
)

SCALES: dict[str, tuple[int, ...]] = {
    "minor": (0, 2, 3, 5, 7, 8, 10),
    "major": (0, 2, 4, 5, 7, 9, 11),
    "harmonic_minor": (0, 2, 3, 5, 7, 8, 11),
    "phrygian": (0, 1, 3, 5, 7, 8, 10),
    "dorian": (0, 2, 3, 5, 7, 9, 10),
}

SCALE_ALIASES: dict[str, str] = {
    "min": "minor",
    "natural_minor": "minor",
    "aeolian": "minor",
    "maj": "major",
    "ionian": "major",
    "harm_minor": "harmonic_minor",
    "harmonic": "harmonic_minor",
}

GENRE_ALIASES: dict[str, str] = {
    "boom_bap": "boombap",
    "boom bap": "boombap",
    "boom-bap": "boombap",
    "lo-fi": "lofi",
    "lo_fi": "lofi",
    "lo fi": "lofi",
    "uk_drill": "drill",
    "ny_drill": "drill",
    "retrowave": "synthwave",
    "deep_house": "house",
    "tech_house": "house",
}

# Genre defaults: BPM, swing (0.0..0.35), default chord degree progressions (0-indexed)
GENRE_PROFILES: dict[str, dict[str, Any]] = {
    "trap": {
        "default_bpm": 140,
        "bpm_range": (130, 155),
        "swing": 0.04,
        "progressions": [
            (0, 5, 6, 0),   # i - VI - VII - i
            (0, 5, 3, 4),   # i - VI - iv - v
            (0, 6, 5, 4),   # i - VII - VI - v
        ],
        "chord_extensions": False,
    },
    "drill": {
        "default_bpm": 142,
        "bpm_range": (138, 146),
        "swing": 0.03,
        "progressions": [
            (0, 0, 5, 4),   # dark i - i - VI - v
            (0, 5, 4, 0),   # i - VI - v - i
            (0, 1, 5, 4),   # phrygian/dark tension
        ],
        "chord_extensions": False,
    },
    "boombap": {
        "default_bpm": 90,
        "bpm_range": (84, 96),
        "swing": 0.16,
        "progressions": [
            (0, 3, 5, 4),   # i7 - iv7 - VI7 - v7
            (1, 4, 0, 5),   # ii7 - v7 - i7 - VI7
            (0, 6, 5, 4),   # i7 - VII7 - VI7 - v7
        ],
        "chord_extensions": True,
    },
    "lofi": {
        "default_bpm": 78,
        "bpm_range": (70, 86),
        "swing": 0.14,
        "progressions": [
            (1, 4, 0, 5),   # ii9 - V9 - I7 - vi7
            (0, 3, 6, 2),   # i9 - iv9 - VII7 - III7
            (3, 4, 2, 5),   # IVmaj7 - V7 - iiim7 - vi7
        ],
        "chord_extensions": True,
    },
    "house": {
        "default_bpm": 124,
        "bpm_range": (120, 128),
        "swing": 0.08,
        "progressions": [
            (0, 5, 2, 6),   # i7 - VI7 - III7 - VII7
            (0, 3, 5, 4),   # i7 - iv7 - VI7 - v7
            (5, 6, 0, 0),   # VI7 - VII7 - i7 - i7
        ],
        "chord_extensions": True,
    },
    "synthwave": {
        "default_bpm": 108,
        "bpm_range": (95, 118),
        "swing": 0.02,
        "progressions": [
            (0, 5, 2, 6),   # i - VI - III - VII
            (5, 6, 0, 4),   # VI - VII - i - v
            (0, 3, 5, 6),   # i - iv - VI - VII
        ],
        "chord_extensions": False,
    },
}

# General MIDI Drum Note Numbers
GM_KICK = 36
GM_RIM = 37
GM_SNARE = 38
GM_CLAP = 39
GM_CLOSED_HAT = 42
GM_PEDAL_HAT = 44
GM_LOW_TOM = 45
GM_OPEN_HAT = 46
GM_MID_TOM = 47
GM_CRASH = 49
GM_PERC = 56


@dataclass(slots=True)
class NoteEvent:
    """Single MIDI & FL Studio Piano Roll note event."""

    number: int
    time: int
    length: int
    velocity: float = 0.8
    pan: float = 0.5
    color: int = 0
    slide: bool = False
    porta: bool = False
    channel: int = 0

    def to_fl_dict(self) -> dict[str, Any]:
        item: dict[str, Any] = {
            "number": max(0, min(127, int(self.number))),
            "time": max(0, int(self.time)),
            "length": max(1, int(self.length)),
            "velocity": round(max(0.02, min(1.0, float(self.velocity))), 3),
            "pan": round(max(0.0, min(1.0, float(self.pan))), 3),
            "color": max(0, min(15, int(self.color))),
        }
        if self.slide:
            item["slide"] = True
        if self.porta:
            item["porta"] = True
        return item


# ---------------------------------------------------------------------------
# Normalization & Scale Helpers
# ---------------------------------------------------------------------------


def normalize_root(root: str) -> tuple[str, int]:
    """Normalize root note name (e.g. 'c#', 'Bb') to (canonical_name, semitone 0..11)."""
    cleaned = str(root or "C").strip().upper().replace("♯", "#").replace("♭", "B")
    if cleaned not in NOTE_TO_SEMITONE:
        raise ValueError(f"Unsupported root note '{root}'. Expected C..B with optional # or b.")
    pc = NOTE_TO_SEMITONE[cleaned]
    return SEMITONE_TO_NAME[pc], pc


def normalize_scale(scale: str) -> tuple[str, tuple[int, ...]]:
    """Normalize scale name to one of the 5 supported scale interval tuples."""
    key = str(scale or "minor").strip().lower().replace(" ", "_").replace("-", "_")
    key = SCALE_ALIASES.get(key, key)
    if key not in SCALES:
        supported = ", ".join(sorted(SCALES))
        raise ValueError(f"Unsupported scale '{scale}'. Supported scales: {supported}")
    return key, SCALES[key]


def normalize_genre(genre: str) -> str:
    """Normalize genre name to one of the 6 supported genres."""
    key = str(genre or "trap").strip().lower()
    key = GENRE_ALIASES.get(key, key)
    if key not in GENRE_PROFILES:
        supported = ", ".join(sorted(GENRE_PROFILES))
        raise ValueError(f"Unsupported genre '{genre}'. Supported genres: {supported}")
    return key


def scale_pitch_classes(root_pc: int, intervals: tuple[int, ...]) -> set[int]:
    """Return the set of pitch classes (0..11) belonging to the scale."""
    return {(root_pc + iv) % 12 for iv in intervals}


def degree_to_midi(root_pc: int, intervals: tuple[int, ...], degree: int, octave: int) -> int:
    """Convert a scale degree (can be negative or >= len(intervals)) to MIDI pitch."""
    n = len(intervals)
    oct_shift, idx = divmod(degree, n)
    midi_num = (octave + 1 + oct_shift) * 12 + root_pc + intervals[idx]
    return max(0, min(127, midi_num))


def snap_to_scale(pitch: int, root_pc: int, intervals: tuple[int, ...]) -> int:
    """Snap any MIDI note number to the nearest pitch inside the scale."""
    allowed = scale_pitch_classes(root_pc, intervals)
    if (pitch % 12) in allowed:
        return max(0, min(127, pitch))
    for delta in range(1, 7):
        if (pitch + delta) <= 127 and ((pitch + delta) % 12) in allowed:
            return pitch + delta
        if (pitch - delta) >= 0 and ((pitch - delta) % 12) in allowed:
            return pitch - delta
    return max(0, min(127, pitch))


def _resolve_output_dir(output_dir: str | Path | None) -> Path:
    if output_dir is None:
        base = Path(tempfile.gettempdir()) / "aether_beats"
    else:
        base = Path(output_dir).expanduser()
    base.mkdir(parents=True, exist_ok=True)
    return base


def _swing_offset_ticks(step_in_bar: int, swing: float) -> int:
    """Delay odd 16th-note subdivisions proportionally to swing amount."""
    if step_in_bar % 2 == 1 and swing > 0.0:
        return int(round(TICKS_PER_STEP * min(0.38, max(0.0, swing))))
    return 0


# ---------------------------------------------------------------------------
# Pure-Python Standard MIDI File (SMF Type 0 & Type 1) Writer
# ---------------------------------------------------------------------------


def _encode_vlq(value: int) -> bytes:
    """Encode a non-negative integer as a MIDI Variable-Length Quantity."""
    val = max(0, int(value))
    chunks = [val & 0x7F]
    val >>= 7
    while val:
        chunks.append((val & 0x7F) | 0x80)
        val >>= 7
    chunks.reverse()
    return bytes(chunks)


def _build_smf_track(
    notes: list[NoteEvent],
    *,
    bpm: float | None = None,
    track_name: str = "Aether Track",
    include_time_sig: bool = False,
) -> bytes:
    """Build a single SMF ``MTrk`` chunk payload from NoteEvents."""
    events: list[tuple[int, int, bytes]] = []

    if track_name:
        name_bytes = track_name.encode("ascii", errors="replace")[:120]
        events.append((0, 0, b"\xFF\x03" + _encode_vlq(len(name_bytes)) + name_bytes))

    if include_time_sig:
        # 4/4 time signature: 4, 2 (2^2 = quarter), 24 MIDI clocks/click, 8 32nds/quarter
        events.append((0, 1, b"\xFF\x58\x04\x04\x02\x18\x08"))

    if bpm is not None:
        us_per_beat = max(1, int(round(60_000_000.0 / max(10.0, float(bpm)))))
        tempo_bytes = us_per_beat.to_bytes(3, byteorder="big")
        events.append((0, 2, b"\xFF\x51\x03" + tempo_bytes))

    for n in notes:
        pitch = max(0, min(127, int(n.number)))
        vel = max(1, min(127, int(round(max(0.02, min(1.0, n.velocity)) * 127.0))))
        ch = max(0, min(15, int(n.channel)))
        start = max(0, int(n.time))
        end = start + max(1, int(n.length))
        # Sort priority: note_off (10) before note_on (20) at identical tick to avoid stuck notes
        events.append((start, 20, bytes((0x90 | ch, pitch, vel))))
        events.append((end, 10, bytes((0x80 | ch, pitch, 0))))

    events.sort(key=lambda item: (item[0], item[1]))

    body = bytearray()
    last_tick = 0
    for tick, _prio, data in events:
        delta = max(0, tick - last_tick)
        body.extend(_encode_vlq(delta))
        body.extend(data)
        last_tick = tick

    # End of Track meta event
    body.extend(b"\x00\xFF\x2F\x00")
    return b"MTrk" + struct.pack(">I", len(body)) + bytes(body)


def write_midi_file(
    path: Path,
    tracks: list[tuple[str, list[NoteEvent]]],
    *,
    bpm: float,
    ppq: int = DEFAULT_PPQ,
) -> Path:
    """Write a Standard MIDI File (Type 0 if 1 track, Type 1 if multi-track)."""
    path.parent.mkdir(parents=True, exist_ok=True)
    smf_format = 0 if len(tracks) == 1 else 1
    header = b"MThd" + struct.pack(">IHHH", 6, smf_format, len(tracks), int(ppq))

    chunks = [header]
    for idx, (name, notes) in enumerate(tracks):
        chunks.append(
            _build_smf_track(
                notes,
                bpm=bpm if idx == 0 else None,
                track_name=name,
                include_time_sig=(idx == 0),
            )
        )

    path.write_bytes(b"".join(chunks))
    return path


def write_pianoroll_json(
    path: Path,
    notes: list[NoteEvent],
    *,
    track_name: str,
    genre: str,
    bpm: float,
    root: str,
    scale: str,
    bars: int,
    seed: int,
    ppq: int = DEFAULT_PPQ,
    clear_existing: bool = True,
) -> dict[str, Any]:
    """Write an FL Studio ``aether_apply.pyscript`` compatible JSON note payload."""
    path.parent.mkdir(parents=True, exist_ok=True)
    payload: dict[str, Any] = {
        "track_name": track_name,
        "genre": genre,
        "bpm": bpm,
        "root": root,
        "scale": scale,
        "bars": bars,
        "ppq": ppq,
        "seed": seed,
        "clear_existing": clear_existing,
        "notes": [n.to_fl_dict() for n in sorted(notes, key=lambda x: (x.time, x.number))],
    }
    tmp = path.with_name(f"{path.name}.tmp")
    tmp.write_text(json.dumps(payload, indent=2, ensure_ascii=False), encoding="utf-8")
    os.replace(tmp, path)
    return payload


# ---------------------------------------------------------------------------
# 1. Drum Pattern Generator
# ---------------------------------------------------------------------------


def _build_drum_notes(
    genre: str,
    bars: int,
    swing: float,
    rng: random.Random,
) -> tuple[list[NoteEvent], list[list[int]]]:
    """Build genre-authentic drum NoteEvents and per-bar kick step positions."""
    notes: list[NoteEvent] = []
    kick_steps_per_bar: list[list[int]] = []

    def add(bar: int, step: float, pitch: int, vel: float, length_steps: float = 0.5, pan: float = 0.5) -> None:
        base_tick = bar * TICKS_PER_BAR + int(round(step * TICKS_PER_STEP))
        if abs(step - round(step)) < 1e-6:
            base_tick += _swing_offset_ticks(int(round(step)), swing)
        if genre == "lofi" and pitch != GM_KICK:
            base_tick += rng.randint(-3, 4)
        notes.append(
            NoteEvent(
                number=pitch,
                time=max(0, base_tick),
                length=max(4, int(round(length_steps * TICKS_PER_STEP))),
                velocity=max(0.15, min(1.0, vel)),
                pan=pan,
                channel=9,
            )
        )

    for bar in range(bars):
        is_turnaround = (bar == bars - 1) or (bar % 4 == 3)
        bar_kicks: list[int] = []

        if genre == "trap":
            bar_kicks = [0, 7, 10] if bar % 2 == 0 else [0, 6, 10, 14]
            for k in bar_kicks:
                add(bar, k, GM_KICK, rng.uniform(0.92, 1.0), 0.75)
            # Half-time clap/snare on beat 3 (step 8)
            add(bar, 8, GM_CLAP, 0.96, 0.75)
            add(bar, 8, GM_SNARE, 0.88, 0.5)
            if is_turnaround:
                add(bar, 15, GM_SNARE, 0.72, 0.4)
            # Crisp 8th/16th hi-hats with 1/32 rolls + velocity ramps
            for step in range(0, 16, 2):
                vel = rng.uniform(0.68, 0.86) if step % 4 == 0 else rng.uniform(0.45, 0.66)
                pan = 0.44 + (0.12 * ((step // 2) % 2))
                add(bar, step, GM_CLOSED_HAT, vel, 0.45, pan=pan)
            # Syncopated 1/16 and 1/32 hi-hat rolls
            roll_step = 11 if bar % 2 == 0 else 14
            for sub in range(4):
                add(
                    bar,
                    roll_step + sub * 0.5,
                    GM_CLOSED_HAT,
                    0.46 + sub * 0.11,
                    0.3,
                    pan=0.38 + sub * 0.08,
                )
            add(bar, 6, GM_OPEN_HAT, 0.74, 1.0, pan=0.58)
            if bar % 2 == 1:
                add(bar, 14, GM_PERC, 0.62, 0.4, pan=0.35)

        elif genre == "drill":
            bar_kicks = [0, 10] if bar % 2 == 0 else [0, 6, 10]
            for k in bar_kicks:
                add(bar, k, GM_KICK, rng.uniform(0.94, 1.0), 0.75)
            # Signature UK/NY Drill snare: beat 3 (step 8) & beat 4.5 (step 14) or bar-2 syncopation
            add(bar, 8, GM_SNARE, 0.95, 0.6)
            add(bar, 14 if bar % 2 == 0 else 12, GM_SNARE, 0.92, 0.6)
            add(bar, 3, GM_RIM, 0.58, 0.35, pan=0.62)
            # Signature 3-3-2 staggered drill hi-hat bounce
            drill_hats = [0, 3, 6, 8, 11, 14]
            for idx, step in enumerate(drill_hats):
                vel = 0.82 if idx % 3 == 0 else rng.uniform(0.52, 0.72)
                add(bar, step, GM_CLOSED_HAT, vel, 0.45, pan=0.45 if idx % 2 == 0 else 0.57)
            if is_turnaround:
                for sub in range(3):
                    add(bar, 14.5 + sub * 0.5, GM_CLOSED_HAT, 0.55 + sub * 0.12, 0.25)
            add(bar, 10, GM_OPEN_HAT, 0.70, 0.9, pan=0.60)

        elif genre == "boombap":
            bar_kicks = [0, 7, 10] if bar % 2 == 0 else [0, 2, 7, 10]
            for k in bar_kicks:
                add(bar, k, GM_KICK, rng.uniform(0.88, 0.98), 0.8)
            # Classic beats 2 & 4 snare + dusty ghost snare
            add(bar, 4, GM_SNARE, 0.95, 0.7)
            add(bar, 12, GM_SNARE, 0.96, 0.7)
            add(bar, 15, GM_SNARE, 0.38, 0.4)
            for step in range(0, 16, 2):
                vel = rng.uniform(0.68, 0.80) if step % 4 == 0 else rng.uniform(0.46, 0.62)
                add(bar, step, GM_CLOSED_HAT, vel, 0.5, pan=0.47)
            if bar % 2 == 1:
                add(bar, 14, GM_OPEN_HAT, 0.66, 1.0, pan=0.56)

        elif genre == "lofi":
            bar_kicks = [0, 7, 10] if bar % 2 == 0 else [0, 10]
            for k in bar_kicks:
                add(bar, k, GM_KICK, rng.uniform(0.74, 0.86), 0.8)
            # Soft rim/snare on beats 2 & 4
            add(bar, 4, GM_RIM, 0.76, 0.6)
            add(bar, 4, GM_SNARE, 0.58, 0.6)
            add(bar, 12, GM_SNARE, 0.78, 0.6)
            for step in range(0, 16, 2):
                vel = rng.uniform(0.48, 0.64) if step % 4 == 0 else rng.uniform(0.32, 0.46)
                add(bar, step, GM_CLOSED_HAT, vel, 0.5, pan=0.54)
            if is_turnaround:
                add(bar, 14, GM_OPEN_HAT, 0.50, 1.2, pan=0.58)

        elif genre == "house":
            # 4-on-the-floor kick
            bar_kicks = [0, 4, 8, 12]
            for k in bar_kicks:
                add(bar, k, GM_KICK, 0.96, 0.75)
            # Crisp clap on beats 2 & 4
            add(bar, 4, GM_CLAP, 0.90, 0.6)
            add(bar, 12, GM_CLAP, 0.92, 0.6)
            # Offbeat open hats (signature house groove) + 16th ghost hats
            for step in (2, 6, 10, 14):
                add(bar, step, GM_OPEN_HAT, 0.80, 1.0, pan=0.56)
            for step in range(16):
                if step % 4 in (1, 3):
                    add(bar, step, GM_CLOSED_HAT, rng.uniform(0.42, 0.58), 0.35, pan=0.44)
            if is_turnaround:
                add(bar, 15, GM_PERC, 0.72, 0.4, pan=0.38)

        else:  # synthwave
            bar_kicks = [0, 4, 8, 12] if bar % 2 == 0 else [0, 4, 8, 10, 12]
            for k in bar_kicks:
                add(bar, k, GM_KICK, 0.95, 0.75)
            # Big gated snare on beats 2 & 4
            add(bar, 4, GM_SNARE, 0.96, 1.0)
            add(bar, 12, GM_SNARE, 0.98, 1.0)
            for step in range(0, 16, 2):
                vel = 0.76 if step % 4 == 0 else 0.56
                add(bar, step, GM_CLOSED_HAT, vel, 0.5, pan=0.52)
            if is_turnaround:
                add(bar, 12, GM_MID_TOM, 0.88, 0.75, pan=0.40)
                add(bar, 13, GM_MID_TOM, 0.84, 0.75, pan=0.45)
                add(bar, 14, GM_LOW_TOM, 0.90, 0.75, pan=0.58)
                add(bar, 15, GM_LOW_TOM, 0.92, 0.75, pan=0.62)

        if bar == 0:
            add(bar, 0, GM_CRASH, 0.76, 2.0, pan=0.55)

        kick_steps_per_bar.append(bar_kicks)

    return notes, kick_steps_per_bar


def generate_drum_pattern_midi(
    genre: str = "trap",
    bpm: float | None = None,
    bars: int = 4,
    output_dir: str | Path | None = None,
    seed: int = 42,
    swing: float | None = None,
    filename_prefix: str = "drums",
) -> dict[str, Any]:
    """Generate a genre-authentic drum pattern as both `.mid` and FL Piano Roll `.json`."""
    norm_genre = normalize_genre(genre)
    profile = GENRE_PROFILES[norm_genre]
    eff_bpm = float(bpm if bpm is not None else profile["default_bpm"])
    eff_bars = max(1, min(64, int(bars)))
    eff_swing = float(profile["swing"] if swing is None else swing)
    rng = random.Random(int(seed))

    notes, kick_steps = _build_drum_notes(norm_genre, eff_bars, eff_swing, rng)
    out_dir = _resolve_output_dir(output_dir)
    midi_path = out_dir / f"{filename_prefix}_{norm_genre}_{int(round(eff_bpm))}bpm.mid"
    json_path = out_dir / f"{filename_prefix}_{norm_genre}_{int(round(eff_bpm))}bpm.json"

    write_midi_file(midi_path, [(f"Drums ({norm_genre})", notes)], bpm=eff_bpm)
    write_pianoroll_json(
        json_path,
        notes,
        track_name=f"Drums ({norm_genre})",
        genre=norm_genre,
        bpm=eff_bpm,
        root="C",
        scale="minor",
        bars=eff_bars,
        seed=int(seed),
    )

    return {
        "ok": True,
        "stem": "drums",
        "genre": norm_genre,
        "bpm": eff_bpm,
        "bars": eff_bars,
        "swing": eff_swing,
        "note_count": len(notes),
        "kick_steps_per_bar": kick_steps,
        "midi_path": str(midi_path),
        "pianoroll_json_path": str(json_path),
    }


# ---------------------------------------------------------------------------
# 2. Scale-Locked Chord Progression Generator
# ---------------------------------------------------------------------------


def _select_progression(genre: str, bars: int, rng: random.Random, progression: list[int] | None) -> list[int]:
    if progression:
        base = [int(d) % 7 for d in progression]
    else:
        choices = GENRE_PROFILES[genre]["progressions"]
        base = list(choices[rng.randrange(len(choices))])
    return [base[i % len(base)] for i in range(bars)]


def _build_chord_notes(
    root_pc: int,
    intervals: tuple[int, ...],
    genre: str,
    bars: int,
    rng: random.Random,
    progression: list[int] | None = None,
) -> tuple[list[NoteEvent], list[int], list[int]]:
    """Generate voice-led scale-locked chords in MIDI 48..72."""
    degrees = _select_progression(genre, bars, rng, progression)
    use_ext = bool(GENRE_PROFILES[genre]["chord_extensions"])
    notes: list[NoteEvent] = []
    chord_roots: list[int] = []

    for bar, deg in enumerate(degrees):
        # Build triad or 7th/9th chord strictly from diatonic scale degrees
        chord_degs = [deg, deg + 2, deg + 4]
        if use_ext:
            chord_degs.append(deg + 6)
            if genre == "lofi":
                chord_degs.append(deg + 8)

        voicing: list[int] = []
        for idx, d in enumerate(chord_degs):
            pitch = degree_to_midi(root_pc, intervals, d, octave=3 if idx == 0 else 4)
            # Keep chords in warm mid register (48..72) via octave folding
            while pitch < 48:
                pitch += 12
            while pitch > 72:
                pitch -= 12
            if pitch not in voicing:
                voicing.append(pitch)
        voicing.sort()

        root_midi = degree_to_midi(root_pc, intervals, deg, octave=3)
        chord_roots.append(root_midi)

        bar_start = bar * TICKS_PER_BAR
        if genre == "house":
            # Syncopated house chord stabs
            hits = [(0, 3), (6, 3), (10, 4)]
        elif genre == "synthwave":
            # Lush sustained pads with subtle re-trigger on beat 3
            hits = [(0, 16)]
        elif genre in ("trap", "drill"):
            # Moody dark sustained bar chords (or half-bar push on bar 4)
            hits = [(0, 15)] if bar != bars - 1 else [(0, 8), (8, 7)]
        else:  # boombap / lofi
            hits = [(0, 14)]

        strum_ticks = 4 if genre in ("lofi", "boombap") else (2 if genre == "trap" else 0)
        for step_start, step_len in hits:
            for v_idx, pitch in enumerate(voicing):
                t = bar_start + step_start * TICKS_PER_STEP + v_idx * strum_ticks
                length = max(12, step_len * TICKS_PER_STEP - v_idx * strum_ticks)
                base_vel = 0.68 if genre == "lofi" else 0.76
                vel = base_vel + rng.uniform(-0.07, 0.07) - (0.02 * v_idx)
                notes.append(
                    NoteEvent(
                        number=pitch,
                        time=t,
                        length=length,
                        velocity=max(0.35, min(0.95, vel)),
                        pan=0.5 + (v_idx - len(voicing) / 2.0) * 0.04,
                        color=1,
                        channel=0,
                    )
                )

    return notes, degrees, chord_roots


def generate_chord_progression_midi(
    root: str = "C",
    scale: str = "minor",
    genre: str = "trap",
    bpm: float | None = None,
    bars: int = 4,
    output_dir: str | Path | None = None,
    seed: int = 42,
    progression: list[int] | None = None,
    filename_prefix: str = "chords",
) -> dict[str, Any]:
    """Generate a scale-locked chord progression as `.mid` and FL Piano Roll `.json`."""
    norm_root, root_pc = normalize_root(root)
    norm_scale, intervals = normalize_scale(scale)
    norm_genre = normalize_genre(genre)
    eff_bpm = float(bpm if bpm is not None else GENRE_PROFILES[norm_genre]["default_bpm"])
    eff_bars = max(1, min(64, int(bars)))
    rng = random.Random(int(seed))

    notes, degrees, chord_roots = _build_chord_notes(
        root_pc, intervals, norm_genre, eff_bars, rng, progression
    )

    out_dir = _resolve_output_dir(output_dir)
    safe_root = norm_root.replace("#", "s")
    midi_path = out_dir / f"{filename_prefix}_{safe_root}_{norm_scale}_{norm_genre}.mid"
    json_path = out_dir / f"{filename_prefix}_{safe_root}_{norm_scale}_{norm_genre}.json"

    write_midi_file(midi_path, [(f"Chords ({norm_root} {norm_scale})", notes)], bpm=eff_bpm)
    write_pianoroll_json(
        json_path,
        notes,
        track_name=f"Chords ({norm_root} {norm_scale})",
        genre=norm_genre,
        bpm=eff_bpm,
        root=norm_root,
        scale=norm_scale,
        bars=eff_bars,
        seed=int(seed),
    )

    return {
        "ok": True,
        "stem": "chords",
        "root": norm_root,
        "scale": norm_scale,
        "genre": norm_genre,
        "bpm": eff_bpm,
        "bars": eff_bars,
        "progression_degrees": degrees,
        "chord_roots": chord_roots,
        "note_count": len(notes),
        "midi_path": str(midi_path),
        "pianoroll_json_path": str(json_path),
    }


# ---------------------------------------------------------------------------
# 3. Scale-Locked Melody Generator
# ---------------------------------------------------------------------------


def _build_melody_notes(
    root_pc: int,
    intervals: tuple[int, ...],
    genre: str,
    bars: int,
    swing: float,
    rng: random.Random,
    progression_degrees: list[int] | None = None,
) -> list[NoteEvent]:
    """Generate an A-A'-B-A'' scale-locked melody in MIDI 60..84."""
    notes: list[NoteEvent] = []
    degrees = progression_degrees or _select_progression(genre, bars, rng, None)

    # Create a rhythmic motif (step, length_steps, relative_degree_offset)
    if genre == "synthwave":
        motif_a = [(0, 2, 0), (2, 2, 2), (4, 2, 4), (6, 2, 2), (8, 2, 5), (10, 2, 4), (12, 2, 2), (14, 2, 0)]
        motif_b = [(0, 2, 4), (2, 2, 5), (4, 2, 7), (6, 2, 5), (8, 4, 4), (12, 4, 2)]
    elif genre == "drill":
        # Haunting sparse top-line with tension intervals
        motif_a = [(0, 3, 0), (3, 3, 2), (6, 2, 1), (8, 4, 4), (12, 3, 2)]
        motif_b = [(0, 3, 4), (3, 3, 5), (6, 2, 4), (8, 4, 2), (12, 4, 0)]
    elif genre in ("lofi", "boombap"):
        motif_a = [(0, 3, 2), (4, 2, 4), (6, 2, 5), (8, 4, 4), (14, 2, 2)]
        motif_b = [(0, 2, 5), (2, 4, 4), (8, 3, 2), (12, 3, 0)]
    elif genre == "house":
        motif_a = [(0, 2, 0), (3, 2, 2), (6, 2, 4), (10, 2, 5), (14, 2, 4)]
        motif_b = [(0, 2, 4), (3, 2, 5), (6, 4, 7), (12, 3, 4)]
    else:  # trap
        motif_a = [(0, 2, 0), (2, 2, 2), (4, 4, 4), (8, 2, 5), (10, 2, 4), (12, 3, 2)]
        motif_b = [(0, 2, 4), (2, 2, 5), (4, 4, 7), (8, 2, 5), (10, 2, 4), (12, 4, 2)]

    for bar in range(bars):
        chord_deg = degrees[bar % len(degrees)]
        section = bar % 4
        motif = motif_b if section == 2 else motif_a
        octave_lift = 7 if (section == 3 and rng.random() < 0.35) else 0

        for idx, (step, length_steps, rel_deg) in enumerate(motif):
            # Subtle variation on A' (bar 2) and A'' (bar 4)
            deg_shift = rel_deg
            if section == 1 and idx == len(motif) - 1:
                deg_shift += 1
            elif section == 3 and idx == len(motif) - 1:
                deg_shift = 0  # Resolve cleanly to chord root

            pitch = degree_to_midi(root_pc, intervals, chord_deg + deg_shift + octave_lift, octave=5)
            while pitch < 60:
                pitch += 12
            while pitch > 84:
                pitch -= 12
            pitch = snap_to_scale(pitch, root_pc, intervals)

            tick = bar * TICKS_PER_BAR + step * TICKS_PER_STEP + _swing_offset_ticks(step, swing)
            vel = 0.80 if step % 4 == 0 else rng.uniform(0.60, 0.76)
            if genre == "lofi":
                vel *= 0.85
            notes.append(
                NoteEvent(
                    number=pitch,
                    time=max(0, tick),
                    length=max(8, int(round(length_steps * TICKS_PER_STEP * 0.92))),
                    velocity=max(0.30, min(0.96, vel)),
                    pan=0.5 + rng.uniform(-0.08, 0.08),
                    color=2,
                    channel=1,
                )
            )

    return notes


def generate_melody_midi(
    root: str = "C",
    scale: str = "minor",
    genre: str = "trap",
    bpm: float | None = None,
    bars: int = 4,
    output_dir: str | Path | None = None,
    seed: int = 42,
    progression_degrees: list[int] | None = None,
    filename_prefix: str = "melody",
) -> dict[str, Any]:
    """Generate a scale-locked lead/pluck melody as `.mid` and FL Piano Roll `.json`."""
    norm_root, root_pc = normalize_root(root)
    norm_scale, intervals = normalize_scale(scale)
    norm_genre = normalize_genre(genre)
    profile = GENRE_PROFILES[norm_genre]
    eff_bpm = float(bpm if bpm is not None else profile["default_bpm"])
    eff_bars = max(1, min(64, int(bars)))
    rng = random.Random(int(seed) + 101)

    notes = _build_melody_notes(
        root_pc,
        intervals,
        norm_genre,
        eff_bars,
        float(profile["swing"]),
        rng,
        progression_degrees=progression_degrees,
    )

    out_dir = _resolve_output_dir(output_dir)
    safe_root = norm_root.replace("#", "s")
    midi_path = out_dir / f"{filename_prefix}_{safe_root}_{norm_scale}_{norm_genre}.mid"
    json_path = out_dir / f"{filename_prefix}_{safe_root}_{norm_scale}_{norm_genre}.json"

    write_midi_file(midi_path, [(f"Melody ({norm_root} {norm_scale})", notes)], bpm=eff_bpm)
    write_pianoroll_json(
        json_path,
        notes,
        track_name=f"Melody ({norm_root} {norm_scale})",
        genre=norm_genre,
        bpm=eff_bpm,
        root=norm_root,
        scale=norm_scale,
        bars=eff_bars,
        seed=int(seed),
    )

    return {
        "ok": True,
        "stem": "melody",
        "root": norm_root,
        "scale": norm_scale,
        "genre": norm_genre,
        "bpm": eff_bpm,
        "bars": eff_bars,
        "note_count": len(notes),
        "midi_path": str(midi_path),
        "pianoroll_json_path": str(json_path),
    }


# ---------------------------------------------------------------------------
# 4. Scale-Locked 808 / Bassline Generator
# ---------------------------------------------------------------------------


def _fold_bass_pitch(pitch: int) -> int:
    """Keep 808/sub bass notes inside punchy sub register MIDI 28..48 (E1..C3)."""
    p = int(pitch)
    while p < 28:
        p += 12
    while p > 48:
        p -= 12
    return p


def _build_808_notes(
    root_pc: int,
    intervals: tuple[int, ...],
    genre: str,
    bars: int,
    swing: float,
    rng: random.Random,
    progression_degrees: list[int] | None = None,
    kick_steps_per_bar: list[list[int]] | None = None,
) -> list[NoteEvent]:
    """Generate scale-locked 808/bass notes aligned to chords & kicks (with drill slides)."""
    degrees = progression_degrees or _select_progression(genre, bars, rng, None)
    notes: list[NoteEvent] = []

    for bar in range(bars):
        deg = degrees[bar % len(degrees)]
        root_bass = _fold_bass_pitch(degree_to_midi(root_pc, intervals, deg, octave=2))
        fifth_bass = _fold_bass_pitch(degree_to_midi(root_pc, intervals, deg + 4, octave=2))
        octave_up = min(60, root_bass + 12)
        bar_start = bar * TICKS_PER_BAR

        if genre == "drill":
            steps = (kick_steps_per_bar[bar] if kick_steps_per_bar and bar < len(kick_steps_per_bar) else [0, 10])
            for idx, st in enumerate(steps):
                next_st = steps[idx + 1] if idx + 1 < len(steps) else 16
                dur = max(2, next_st - st) * TICKS_PER_STEP - 4
                notes.append(
                    NoteEvent(
                        number=root_bass,
                        time=bar_start + st * TICKS_PER_STEP,
                        length=max(12, dur),
                        velocity=0.95,
                        color=3,
                        channel=2,
                    )
                )
            # Signature drill high-octave FL Studio slide glide on bar 2 / 4 turnaround
            if bar % 2 == 1:
                notes.append(
                    NoteEvent(
                        number=octave_up,
                        time=bar_start + 13 * TICKS_PER_STEP,
                        length=12,
                        velocity=0.92,
                        color=3,
                        slide=True,
                        channel=2,
                    )
                )
                slide_target = snap_to_scale(octave_up + 3, root_pc, intervals)
                notes.append(
                    NoteEvent(
                        number=slide_target,
                        time=bar_start + 14 * TICKS_PER_STEP + 12,
                        length=10,
                        velocity=0.90,
                        color=3,
                        slide=True,
                        channel=2,
                    )
                )

        elif genre == "trap":
            steps = (kick_steps_per_bar[bar] if kick_steps_per_bar and bar < len(kick_steps_per_bar) else [0, 7, 10])
            for idx, st in enumerate(steps):
                next_st = steps[idx + 1] if idx + 1 < len(steps) else 16
                dur = max(2, next_st - st) * TICKS_PER_STEP - 4
                pitch = root_bass
                if bar == bars - 1 and idx == len(steps) - 1:
                    pitch = octave_up if rng.random() < 0.5 else fifth_bass
                notes.append(
                    NoteEvent(
                        number=pitch,
                        time=bar_start + st * TICKS_PER_STEP,
                        length=max(12, dur),
                        velocity=0.96 if idx == 0 else 0.90,
                        color=3,
                        channel=2,
                    )
                )

        elif genre == "house":
            # Rolling syncopated octave bass
            pattern = [(0, 2, root_bass), (3, 2, root_bass), (6, 2, octave_up), (8, 2, root_bass), (11, 2, fifth_bass), (14, 2, octave_up)]
            for st, ln, p in pattern:
                notes.append(
                    NoteEvent(
                        number=p,
                        time=bar_start + st * TICKS_PER_STEP + _swing_offset_ticks(st, swing),
                        length=ln * TICKS_PER_STEP - 4,
                        velocity=0.88,
                        color=3,
                        channel=2,
                    )
                )

        elif genre == "synthwave":
            # Driving 8th-note synth bass pulse
            for st in range(0, 16, 2):
                p = octave_up if (st == 14 and bar % 2 == 1) else root_bass
                notes.append(
                    NoteEvent(
                        number=p,
                        time=bar_start + st * TICKS_PER_STEP,
                        length=int(TICKS_PER_STEP * 1.75),
                        velocity=0.90 if st % 4 == 0 else 0.78,
                        color=3,
                        channel=2,
                    )
                )

        else:  # boombap / lofi
            pattern = [(0, 6, root_bass), (7, 3, fifth_bass), (10, 5, root_bass)]
            for st, ln, p in pattern:
                notes.append(
                    NoteEvent(
                        number=p,
                        time=bar_start + st * TICKS_PER_STEP + _swing_offset_ticks(st, swing),
                        length=ln * TICKS_PER_STEP - 4,
                        velocity=0.84 if genre == "boombap" else 0.76,
                        color=3,
                        channel=2,
                    )
                )

    return notes


def generate_808_bass_midi(
    root: str = "C",
    scale: str = "minor",
    genre: str = "trap",
    bpm: float | None = None,
    bars: int = 4,
    output_dir: str | Path | None = None,
    seed: int = 42,
    progression_degrees: list[int] | None = None,
    kick_steps_per_bar: list[list[int]] | None = None,
    filename_prefix: str = "bass_808",
) -> dict[str, Any]:
    """Generate a scale-locked 808/bass pattern as `.mid` and FL Piano Roll `.json`."""
    norm_root, root_pc = normalize_root(root)
    norm_scale, intervals = normalize_scale(scale)
    norm_genre = normalize_genre(genre)
    profile = GENRE_PROFILES[norm_genre]
    eff_bpm = float(bpm if bpm is not None else profile["default_bpm"])
    eff_bars = max(1, min(64, int(bars)))
    rng = random.Random(int(seed) + 202)

    notes = _build_808_notes(
        root_pc,
        intervals,
        norm_genre,
        eff_bars,
        float(profile["swing"]),
        rng,
        progression_degrees=progression_degrees,
        kick_steps_per_bar=kick_steps_per_bar,
    )

    out_dir = _resolve_output_dir(output_dir)
    safe_root = norm_root.replace("#", "s")
    midi_path = out_dir / f"{filename_prefix}_{safe_root}_{norm_scale}_{norm_genre}.mid"
    json_path = out_dir / f"{filename_prefix}_{safe_root}_{norm_scale}_{norm_genre}.json"

    write_midi_file(midi_path, [(f"808 Bass ({norm_root} {norm_scale})", notes)], bpm=eff_bpm)
    write_pianoroll_json(
        json_path,
        notes,
        track_name=f"808 Bass ({norm_root} {norm_scale})",
        genre=norm_genre,
        bpm=eff_bpm,
        root=norm_root,
        scale=norm_scale,
        bars=eff_bars,
        seed=int(seed),
    )

    return {
        "ok": True,
        "stem": "bass_808",
        "root": norm_root,
        "scale": norm_scale,
        "genre": norm_genre,
        "bpm": eff_bpm,
        "bars": eff_bars,
        "has_slides": any(n.slide for n in notes),
        "note_count": len(notes),
        "midi_path": str(midi_path),
        "pianoroll_json_path": str(json_path),
    }


# ---------------------------------------------------------------------------
# 5. Full Harmonically-Locked Beat Bundle Generator
# ---------------------------------------------------------------------------


def generate_full_beat_bundle(
    genre: str = "trap",
    root: str = "C",
    scale: str = "minor",
    bpm: float | None = None,
    bars: int = 4,
    output_dir: str | Path | None = None,
    seed: int = 42,
    swing: float | None = None,
    progression: list[int] | None = None,
) -> dict[str, Any]:
    """Generate a full synchronized 4-stem beat bundle (drums, chords, melody, 808).

    All stems share the exact same key, scale, chord progression, kick pocket,
    BPM, and bar length. Also writes a combined Type 1 multi-track `.mid` and
    a `bundle_manifest.json` suitable for sharing on Aether's Blackboard.
    """
    norm_genre = normalize_genre(genre)
    norm_root, root_pc = normalize_root(root)
    norm_scale, intervals = normalize_scale(scale)
    profile = GENRE_PROFILES[norm_genre]
    eff_bpm = float(bpm if bpm is not None else profile["default_bpm"])
    eff_bars = max(1, min(64, int(bars)))
    eff_swing = float(profile["swing"] if swing is None else swing)
    out_dir = _resolve_output_dir(output_dir)

    rng_drums = random.Random(int(seed))
    rng_chords = random.Random(int(seed) + 17)
    rng_melody = random.Random(int(seed) + 101)
    rng_808 = random.Random(int(seed) + 202)

    drum_notes, kick_steps = _build_drum_notes(norm_genre, eff_bars, eff_swing, rng_drums)
    chord_notes, degrees, chord_roots = _build_chord_notes(
        root_pc, intervals, norm_genre, eff_bars, rng_chords, progression
    )
    melody_notes = _build_melody_notes(
        root_pc, intervals, norm_genre, eff_bars, eff_swing, rng_melody, progression_degrees=degrees
    )
    bass_notes = _build_808_notes(
        root_pc,
        intervals,
        norm_genre,
        eff_bars,
        eff_swing,
        rng_808,
        progression_degrees=degrees,
        kick_steps_per_bar=kick_steps,
    )

    safe_root = norm_root.replace("#", "s")
    tag = f"{norm_genre}_{safe_root}_{norm_scale}_{int(round(eff_bpm))}bpm"

    stems_spec: dict[str, tuple[str, list[NoteEvent]]] = {
        "drums": (f"Drums ({norm_genre})", drum_notes),
        "chords": (f"Chords ({norm_root} {norm_scale})", chord_notes),
        "melody": (f"Melody ({norm_root} {norm_scale})", melody_notes),
        "bass_808": (f"808 Bass ({norm_root} {norm_scale})", bass_notes),
    }

    stems_out: dict[str, dict[str, Any]] = {}
    for stem_key, (track_title, note_list) in stems_spec.items():
        m_path = out_dir / f"{stem_key}_{tag}.mid"
        j_path = out_dir / f"{stem_key}_{tag}.json"
        write_midi_file(m_path, [(track_title, note_list)], bpm=eff_bpm)
        write_pianoroll_json(
            j_path,
            note_list,
            track_name=track_title,
            genre=norm_genre,
            bpm=eff_bpm,
            root=norm_root,
            scale=norm_scale,
            bars=eff_bars,
            seed=int(seed),
        )
        stems_out[stem_key] = {
            "track_name": track_title,
            "note_count": len(note_list),
            "midi_path": str(m_path),
            "pianoroll_json_path": str(j_path),
        }

    # Combined multi-track SMF Type 1 MIDI file
    combined_midi_path = out_dir / f"full_beat_{tag}.mid"
    write_midi_file(
        combined_midi_path,
        [(title, nlist) for title, nlist in stems_spec.values()],
        bpm=eff_bpm,
    )

    result: dict[str, Any] = {
        "ok": True,
        "genre": norm_genre,
        "root": norm_root,
        "scale": norm_scale,
        "bpm": eff_bpm,
        "bars": eff_bars,
        "swing": eff_swing,
        "seed": int(seed),
        "progression_degrees": degrees,
        "chord_roots": chord_roots,
        "kick_steps_per_bar": kick_steps,
        "output_dir": str(out_dir),
        "combined_midi_path": str(combined_midi_path),
        "stems": stems_out,
        "pattern_map": {
            "drums": 1,
            "chords": 2,
            "melody": 3,
            "bass_808": 4,
        },
        "mixer_map": {
            "kick": 1,
            "snare_clap": 2,
            "hihats": 3,
            "bass_808": 4,
            "chords": 5,
            "melody": 6,
        },
        "mido_installed": mido is not None,
    }

    manifest_path = out_dir / f"bundle_manifest_{tag}.json"
    manifest_path.write_text(json.dumps(result, indent=2, ensure_ascii=False), encoding="utf-8")
    result["manifest_path"] = str(manifest_path)
    return result


__all__ = [
    "DEFAULT_PPQ",
    "GENRE_PROFILES",
    "SCALES",
    "NoteEvent",
    "generate_808_bass_midi",
    "generate_chord_progression_midi",
    "generate_drum_pattern_midi",
    "generate_full_beat_bundle",
    "generate_melody_midi",
    "normalize_genre",
    "normalize_root",
    "normalize_scale",
    "scale_pitch_classes",
    "write_midi_file",
    "write_pianoroll_json",
]
