//! Pure-Rust FL Studio Beat, MIDI (SMF Type 0/1), Atomic Dropbox RPC Bridge,
//! WinMM MIDI CC Fast-Path, and Embedded Script Installer for Aether v3.0.
//!
//! Zero external C MIDI libraries, zero Python runtime dependencies, zero LLM tokens:
//! - Generates 100% valid Standard MIDI Files (`.mid` SMF Type 0 & Type 1) in microseconds.
//! - Generates scale-locked musical stems (`drums`, `chords`, `melody`, `bass_808`, `full_bundle`)
//!   across 6 genres (`trap`, `drill`, `boombap`, `lofi`, `house`, `synthwave`) and 5 scales
//!   (`minor`, `major`, `harmonic_minor`, `phrygian`, `dorian`) in any key `C..B`.
//! - Writes atomic Piano Roll JSON payloads (`%TEMP%\aether_pianoroll_score.json`) matching
//!   `fl_scripts/aether_apply.pyscript` (`ppq = 96`, `velocity` in `0.02..=1.0`, drill `slide` markers).
//! - Communicates with `fl_scripts/device_AetherBridge.py` via atomic temp-file + rename JSON RPC
//!   (`aether_fl_rpc.json` -> `aether_fl_rpc_resp.json`), heartbeat reader (`aether_fl_heartbeat.json`),
//!   and native Windows WinMM `midiOutShortMsg` CC fast-path (`#[cfg(windows)]`).
//! - Embeds both FL Studio Python scripts directly into `Aether.exe` via `include_str!`.

use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use uuid::Uuid;

use crate::memory::SessionMemory;
use crate::protocol::{FlBeatRequest, FlBeatResult, FlNote, FlPianoRollPayload, FlStatus};

// ---------------------------------------------------------------------------
// Embedded FL Studio Scripts & Protocol Constants
// ---------------------------------------------------------------------------

/// Embedded FL Studio MIDI Controller script compiled directly into `Aether.exe`.
pub const EMBEDDED_AETHER_BRIDGE_PY: &str = include_str!("../fl_scripts/device_AetherBridge.py");

/// Embedded FL Studio Piano Roll script compiled directly into `Aether.exe`.
pub const EMBEDDED_AETHER_APPLY_PYSCRIPT: &str =
    include_str!("../fl_scripts/aether_apply.pyscript");

/// Standard FL Studio Piano Roll PPQ (Pulses Per Quarter note).
pub const DEFAULT_PPQ: u16 = 96;
/// 16th-note grid steps per 4/4 bar.
pub const STEPS_PER_BAR: u32 = 16;
/// Ticks per 1/16 note (`96 / 4 = 24`).
pub const TICKS_PER_STEP: u32 = 24;
/// Ticks per 4/4 bar (`24 * 16 = 384`).
pub const TICKS_PER_BAR: u32 = TICKS_PER_STEP * STEPS_PER_BAR;

/// Direct MIDI CC numbers matching `fl_scripts/device_AetherBridge.py`.
pub const CC_TRANSPORT: u8 = 110;
pub const CC_SELECT_PATTERN: u8 = 111;
pub const CC_TEMPO_COARSE: u8 = 112;
pub const CC_FOCUS_WINDOW: u8 = 113;
pub const CC_MASTER_VOLUME: u8 = 114;
pub const CC_DOORBELL: u8 = 119;
pub const CC_MIXER_VOL_START: u8 = 20;
pub const CC_MIXER_VOL_END: u8 = 35;
pub const CC_MIXER_MUTE_START: u8 = 40;
pub const CC_MIXER_MUTE_END: u8 = 55;

/// Shared dropbox RPC filenames matching `device_AetherBridge.py` and `aether_apply.pyscript`.
pub const RPC_REQUEST_FILENAME: &str = "aether_fl_rpc.json";
pub const RPC_RESPONSE_FILENAME: &str = "aether_fl_rpc_resp.json";
pub const RPC_HEARTBEAT_FILENAME: &str = "aether_fl_heartbeat.json";
pub const PIANOROLL_SCORE_FILENAME: &str = "aether_pianoroll_score.json";

/// Maximum age in seconds for `aether_fl_heartbeat.json` to be considered live.
pub const HEARTBEAT_FRESH_SECS: f64 = 6.0;

/// Supported canonical scale names.
pub const SUPPORTED_SCALES: [&str; 5] = [
    "minor",
    "major",
    "harmonic_minor",
    "phrygian",
    "dorian",
];

/// Supported canonical genre names.
pub const SUPPORTED_GENRES: [&str; 6] = [
    "trap",
    "drill",
    "boombap",
    "lofi",
    "house",
    "synthwave",
];

const SEMITONE_NAMES: [&str; 12] = [
    "C", "C#", "D", "D#", "E", "F", "F#", "G", "G#", "A", "A#", "B",
];

const SCALE_MINOR: [u8; 7] = [0, 2, 3, 5, 7, 8, 10];
const SCALE_MAJOR: [u8; 7] = [0, 2, 4, 5, 7, 9, 11];
const SCALE_HARMONIC_MINOR: [u8; 7] = [0, 2, 3, 5, 7, 8, 11];
const SCALE_PHRYGIAN: [u8; 7] = [0, 1, 3, 5, 7, 8, 10];
const SCALE_DORIAN: [u8; 7] = [0, 2, 3, 5, 7, 9, 10];

// General MIDI drum map (Channel 10 / 0-indexed channel 9)
const GM_KICK: u8 = 36;
const GM_RIM: u8 = 37;
const GM_SNARE: u8 = 38;
const GM_CLAP: u8 = 39;
const GM_CLOSED_HAT: u8 = 42;
const GM_LOW_TOM: u8 = 45;
const GM_OPEN_HAT: u8 = 46;
const GM_MID_TOM: u8 = 47;
const GM_CRASH: u8 = 49;
const GM_PERC: u8 = 56;

#[cfg(windows)]
const DEFAULT_MIDI_PORT_HINTS: [&str; 3] = ["AetherBridge", "Aether MIDI", "loopMIDI"];

// ---------------------------------------------------------------------------
// Deterministic Zero-Dependency PRNG (SplitMix64)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct DeterministicRng {
    state: u64,
}

impl DeterministicRng {
    fn new(seed: u64) -> Self {
        Self {
            state: seed.wrapping_add(0x9E37_79B9_7F4A_7C15),
        }
    }

    #[inline]
    fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// Uniform float in `[0.0, 1.0)`.
    #[inline]
    fn next_f32(&mut self) -> f32 {
        let bits = (self.next_u64() >> 40) as u32;
        (bits as f32) / ((1u32 << 24) as f32)
    }

    /// Uniform float in `[lo, hi]`.
    #[inline]
    fn uniform_f32(&mut self, lo: f32, hi: f32) -> f32 {
        if hi <= lo {
            return lo;
        }
        lo + self.next_f32() * (hi - lo)
    }

    /// Uniform integer in `0..upper`.
    #[inline]
    fn range_usize(&mut self, upper: usize) -> usize {
        if upper <= 1 {
            return 0;
        }
        (self.next_u64() as usize) % upper
    }

    /// Uniform integer in `[lo, hi]` (inclusive).
    #[inline]
    fn range_i32(&mut self, lo: i32, hi: i32) -> i32 {
        if hi <= lo {
            return lo;
        }
        let span = (hi as i64 - lo as i64 + 1) as u64;
        lo + ((self.next_u64() % span) as i32)
    }
}

// ---------------------------------------------------------------------------
// Music Theory Normalization & Scale Lock Helpers
// ---------------------------------------------------------------------------

/// Normalize a musical root note name (e.g. `"c#"`, `"Db"`, `"F♯"`, `"Bb"`) to
/// `(canonical_sharp_name, semitone_0_to_11)`.
pub fn normalize_root(root: &str) -> Result<(&'static str, u8), String> {
    let cleaned = root
        .trim()
        .to_ascii_uppercase()
        .replace('♯', "#")
        .replace('♭', "B");
    let key = if cleaned.is_empty() {
        "C"
    } else {
        cleaned.as_str()
    };
    let pc = match key {
        "C" | "B#" => 0,
        "C#" | "DB" => 1,
        "D" => 2,
        "D#" | "EB" => 3,
        "E" | "FB" => 4,
        "F" | "E#" => 5,
        "F#" | "GB" => 6,
        "G" => 7,
        "G#" | "AB" => 8,
        "A" => 9,
        "A#" | "BB" => 10,
        "B" | "CB" => 11,
        other => {
            return Err(format!(
                "Unsupported root note '{other}'. Expected C..B with optional # or b."
            ));
        }
    };
    Ok((SEMITONE_NAMES[pc as usize], pc))
}

/// Normalize a scale name to one of the 5 supported canonical scales and its 7-note interval set.
pub fn normalize_scale(scale: &str) -> Result<(&'static str, &'static [u8; 7]), String> {
    let cleaned = scale
        .trim()
        .to_ascii_lowercase()
        .replace([' ', '-'], "_");
    let canonical = match cleaned.as_str() {
        "" | "minor" | "min" | "natural_minor" | "aeolian" => ("minor", &SCALE_MINOR),
        "major" | "maj" | "ionian" => ("major", &SCALE_MAJOR),
        "harmonic_minor" | "harm_minor" | "harmonic" => ("harmonic_minor", &SCALE_HARMONIC_MINOR),
        "phrygian" => ("phrygian", &SCALE_PHRYGIAN),
        "dorian" => ("dorian", &SCALE_DORIAN),
        other => {
            return Err(format!(
                "Unsupported scale '{other}'. Supported scales: {}",
                SUPPORTED_SCALES.join(", ")
            ));
        }
    };
    Ok(canonical)
}

/// Normalize a genre name (handling aliases like `boom_bap`, `lo-fi`, `uk_drill`, `retrowave`).
pub fn normalize_genre(genre: &str) -> Result<&'static str, String> {
    let cleaned = genre
        .trim()
        .to_ascii_lowercase()
        .replace([' ', '-'], "_");
    match cleaned.as_str() {
        "" | "trap" | "dark_trap" | "atl_trap" => Ok("trap"),
        "drill" | "uk_drill" | "ny_drill" => Ok("drill"),
        "boombap" | "boom_bap" => Ok("boombap"),
        "lofi" | "lo_fi" => Ok("lofi"),
        "house" | "deep_house" | "tech_house" => Ok("house"),
        "synthwave" | "retrowave" | "outrun" => Ok("synthwave"),
        other => Err(format!(
            "Unsupported genre '{other}'. Supported genres: {}",
            SUPPORTED_GENRES.join(", ")
        )),
    }
}

/// Normalize a requested stem name into canonical `"drums"`, `"chords"`, `"melody"`,
/// `"bass_808"`, or `"full_bundle"`.
pub fn normalize_stem(stem: &str) -> Result<&'static str, String> {
    let cleaned = stem
        .trim()
        .to_ascii_lowercase()
        .replace([' ', '-'], "_");
    match cleaned.as_str() {
        "" | "full" | "full_bundle" | "bundle" | "all" => Ok("full_bundle"),
        "drums" | "drum" | "percussion" | "beat" => Ok("drums"),
        "chords" | "chord" | "pads" | "harmony" => Ok("chords"),
        "melody" | "lead" | "topline" | "arp" => Ok("melody"),
        "bass" | "bass_808" | "808" | "sub" | "bassline" => Ok("bass_808"),
        other => Err(format!(
            "Unsupported stem '{other}'. Expected drums, chords, melody, bass_808, or full_bundle."
        )),
    }
}

/// Genre musical profile metadata.
#[derive(Debug, Clone, Copy)]
struct GenreProfile {
    default_bpm: f32,
    swing: f32,
    progressions: &'static [[i32; 4]],
    chord_extensions: bool,
}

fn genre_profile(genre: &str) -> GenreProfile {
    const TRAP_PROGS: [[i32; 4]; 3] = [[0, 5, 6, 0], [0, 5, 3, 4], [0, 6, 5, 4]];
    const DRILL_PROGS: [[i32; 4]; 3] = [[0, 0, 5, 4], [0, 5, 4, 0], [0, 1, 5, 4]];
    const BOOMBAP_PROGS: [[i32; 4]; 3] = [[0, 3, 5, 4], [1, 4, 0, 5], [0, 6, 5, 4]];
    const LOFI_PROGS: [[i32; 4]; 3] = [[1, 4, 0, 5], [0, 3, 6, 2], [3, 4, 2, 5]];
    const HOUSE_PROGS: [[i32; 4]; 3] = [[0, 5, 2, 6], [0, 3, 5, 4], [5, 6, 0, 0]];
    const SYNTHWAVE_PROGS: [[i32; 4]; 3] = [[0, 5, 2, 6], [5, 6, 0, 4], [0, 3, 5, 6]];

    match genre {
        "drill" => GenreProfile {
            default_bpm: 142.0,
            swing: 0.03,
            progressions: &DRILL_PROGS,
            chord_extensions: false,
        },
        "boombap" => GenreProfile {
            default_bpm: 90.0,
            swing: 0.16,
            progressions: &BOOMBAP_PROGS,
            chord_extensions: true,
        },
        "lofi" => GenreProfile {
            default_bpm: 78.0,
            swing: 0.14,
            progressions: &LOFI_PROGS,
            chord_extensions: true,
        },
        "house" => GenreProfile {
            default_bpm: 124.0,
            swing: 0.08,
            progressions: &HOUSE_PROGS,
            chord_extensions: true,
        },
        "synthwave" => GenreProfile {
            default_bpm: 108.0,
            swing: 0.02,
            progressions: &SYNTHWAVE_PROGS,
            chord_extensions: false,
        },
        _ => GenreProfile {
            default_bpm: 140.0,
            swing: 0.04,
            progressions: &TRAP_PROGS,
            chord_extensions: false,
        },
    }
}

/// Default BPM for a genre (returns `140.0` for unrecognized names).
pub fn genre_default_bpm(genre: &str) -> f32 {
    normalize_genre(genre)
        .map(|g| genre_profile(g).default_bpm)
        .unwrap_or(140.0)
}

/// Return a 12-element boolean lookup table of pitch classes (`0..12`) in the scale.
pub fn scale_pitch_classes(root_pc: u8, intervals: &[u8; 7]) -> [bool; 12] {
    let mut allowed = [false; 12];
    for &iv in intervals {
        allowed[((root_pc + iv) % 12) as usize] = true;
    }
    allowed
}

/// Convert a diatonic scale degree (may be negative or `>= 7`) and octave into a MIDI note (`0..=127`).
pub fn degree_to_midi(root_pc: u8, intervals: &[u8; 7], degree: i32, octave: i32) -> u8 {
    let n = intervals.len() as i32;
    let oct_shift = degree.div_euclid(n);
    let idx = degree.rem_euclid(n) as usize;
    let midi_num = (octave + 1 + oct_shift) * 12 + (root_pc as i32) + (intervals[idx] as i32);
    midi_num.clamp(0, 127) as u8
}

/// Snap any MIDI note number to the nearest pitch belonging to the given scale.
pub fn snap_to_scale(pitch: u8, root_pc: u8, intervals: &[u8; 7]) -> u8 {
    let allowed = scale_pitch_classes(root_pc, intervals);
    let p = pitch.min(127) as i32;
    if allowed[(p % 12) as usize] {
        return p as u8;
    }
    for delta in 1..=6 {
        let up = p + delta;
        if up <= 127 && allowed[(up % 12) as usize] {
            return up as u8;
        }
        let down = p - delta;
        if down >= 0 && allowed[(down % 12) as usize] {
            return down as u8;
        }
    }
    p as u8
}

#[inline]
fn swing_offset_ticks(step_in_bar: u32, swing: f32) -> u32 {
    if step_in_bar % 2 == 1 && swing > 0.0 {
        (TICKS_PER_STEP as f32 * swing.clamp(0.0, 0.38)).round() as u32
    } else {
        0
    }
}

#[inline]
fn fold_pitch_range(mut pitch: i32, lo: i32, hi: i32) -> u8 {
    while pitch < lo {
        pitch += 12;
    }
    while pitch > hi {
        pitch -= 12;
    }
    pitch.clamp(0, 127) as u8
}

#[inline]
fn round3(v: f32) -> f32 {
    (v * 1000.0).round() / 1000.0
}

// ---------------------------------------------------------------------------
// Pure-Rust Standard MIDI File (SMF Type 0 & Type 1) Binary Writer
// ---------------------------------------------------------------------------

/// Internal MIDI & FL Studio Piano Roll note event carrying MIDI channel routing.
#[derive(Debug, Clone, PartialEq)]
pub struct MidiNote {
    pub number: u8,
    pub time: u32,
    pub length: u32,
    pub velocity: f32,
    pub pan: f32,
    pub color: u8,
    pub slide: bool,
    pub porta: bool,
    pub channel: u8,
}

impl MidiNote {
    /// Convert to wire-protocol `FlNote` matching `fl_scripts/aether_apply.pyscript`.
    pub fn to_fl_note(&self) -> FlNote {
        FlNote {
            number: self.number.min(127),
            time: self.time,
            length: self.length.max(1),
            velocity: round3(self.velocity.clamp(0.02, 1.0)),
            pan: round3(self.pan.clamp(0.0, 1.0)),
            color: self.color.min(15),
            slide: self.slide,
            porta: self.porta,
        }
    }
}

/// Encode a non-negative integer as a Standard MIDI Variable-Length Quantity (VLQ).
pub fn encode_vlq(mut value: u32) -> Vec<u8> {
    let mut chunks = Vec::with_capacity(4);
    chunks.push((value & 0x7F) as u8);
    value >>= 7;
    while value > 0 {
        chunks.push(((value & 0x7F) as u8) | 0x80);
        value >>= 7;
    }
    chunks.reverse();
    chunks
}

fn build_smf_track_chunk(
    notes: &[MidiNote],
    bpm: Option<f32>,
    track_name: &str,
    include_time_sig: bool,
) -> Vec<u8> {
    // Tuple: (tick, priority, pitch_tiebreak, payload_bytes)
    // Priority ordering: meta events (0..=2) -> Note Off (10) -> Note On (20)
    // Placing Note Off before Note On at identical ticks avoids stuck notes in DAWs.
    let mut events: Vec<(u32, u8, u8, Vec<u8>)> = Vec::with_capacity(notes.len() * 2 + 4);

    if !track_name.is_empty() {
        let name_bytes: Vec<u8> = track_name
            .bytes()
            .take(120)
            .map(|b| if b.is_ascii() { b } else { b'?' })
            .collect();
        let mut meta = Vec::with_capacity(2 + 4 + name_bytes.len());
        meta.push(0xFF);
        meta.push(0x03);
        meta.extend_from_slice(&encode_vlq(name_bytes.len() as u32));
        meta.extend_from_slice(&name_bytes);
        events.push((0, 0, 0, meta));
    }

    if include_time_sig {
        // 4/4 time signature: nn=4, dd=2 (2^2=quarter), cc=24 clocks/click, bb=8 32nds/quarter
        events.push((0, 1, 0, vec![0xFF, 0x58, 0x04, 0x04, 0x02, 0x18, 0x08]));
    }

    if let Some(tempo_bpm) = bpm {
        let clamped_bpm = tempo_bpm.clamp(10.0, 522.0) as f64;
        let us_per_beat = (60_000_000.0 / clamped_bpm).round().clamp(1.0, 16_777_215.0) as u32;
        events.push((
            0,
            2,
            0,
            vec![
                0xFF,
                0x51,
                0x03,
                ((us_per_beat >> 16) & 0xFF) as u8,
                ((us_per_beat >> 8) & 0xFF) as u8,
                (us_per_beat & 0xFF) as u8,
            ],
        ));
    }

    for n in notes {
        let pitch = n.number.min(127);
        let vel = (n.velocity.clamp(0.02, 1.0) * 127.0).round().clamp(1.0, 127.0) as u8;
        let ch = n.channel.min(15);
        let start = n.time;
        let end = start.saturating_add(n.length.max(1));

        events.push((start, 20, pitch, vec![0x90 | ch, pitch, vel]));
        events.push((end, 10, pitch, vec![0x80 | ch, pitch, 0x00]));
    }

    events.sort_by_key(|e| (e.0, e.1, e.2));

    let mut body = Vec::with_capacity(events.len() * 6 + 4);
    let mut last_tick: u32 = 0;
    for (tick, _prio, _pitch, data) in events {
        let delta = tick.saturating_sub(last_tick);
        body.extend_from_slice(&encode_vlq(delta));
        body.extend_from_slice(&data);
        last_tick = tick;
    }

    // End of Track meta-event (delta=0, FF 2F 00)
    body.extend_from_slice(&[0x00, 0xFF, 0x2F, 0x00]);

    let mut chunk = Vec::with_capacity(8 + body.len());
    chunk.extend_from_slice(b"MTrk");
    chunk.extend_from_slice(&(body.len() as u32).to_be_bytes());
    chunk.extend_from_slice(&body);
    chunk
}

/// Build a complete Standard MIDI File byte buffer (SMF Type 0 for 1 track, SMF Type 1 for multi-track).
pub fn build_smf_bytes(tracks: &[(&str, &[MidiNote])], bpm: f32, ppq: u16) -> Vec<u8> {
    let track_count = tracks.len().max(1);
    let smf_format: u16 = if track_count == 1 { 0 } else { 1 };
    let effective_ppq = ppq.max(1) & 0x7FFF;

    let mut out = Vec::with_capacity(14 + track_count * 256);
    out.extend_from_slice(b"MThd");
    out.extend_from_slice(&6u32.to_be_bytes());
    out.extend_from_slice(&smf_format.to_be_bytes());
    out.extend_from_slice(&(track_count as u16).to_be_bytes());
    out.extend_from_slice(&effective_ppq.to_be_bytes());

    if tracks.is_empty() {
        let empty: [MidiNote; 0] = [];
        out.extend_from_slice(&build_smf_track_chunk(&empty, Some(bpm), "Aether Track", true));
    } else {
        for (idx, (name, notes)) in tracks.iter().enumerate() {
            out.extend_from_slice(&build_smf_track_chunk(
                notes,
                if idx == 0 { Some(bpm) } else { None },
                name,
                idx == 0,
            ));
        }
    }

    out
}

/// Atomically write raw bytes to `path` using a same-directory unique temp file + rename.
pub fn atomic_write_bytes(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("Failed to create directory {}: {e}", parent.display()))?;
    }
    let file_name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("aether_file");
    let suffix = &Uuid::new_v4().simple().to_string()[..8];
    let tmp_path = path.with_file_name(format!(".{file_name}.{suffix}.tmp"));

    fs::write(&tmp_path, bytes)
        .map_err(|e| format!("Failed to write temp file {}: {e}", tmp_path.display()))?;

    let mut last_err = None;
    for attempt in 0..4 {
        match fs::rename(&tmp_path, path) {
            Ok(()) => return Ok(()),
            Err(e) => {
                last_err = Some(e);
                if attempt < 3 {
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
        }
    }
    let _ = fs::remove_file(&tmp_path);
    Err(format!(
        "Atomic rename failed for {}: {}",
        path.display(),
        last_err.map(|e| e.to_string()).unwrap_or_default()
    ))
}

/// Atomically serialize a JSON payload to `path` via temp-file + rename so FL Studio never
/// observes a half-written JSON file.
pub fn atomic_write_json<T: Serialize>(path: &Path, payload: &T) -> Result<(), String> {
    let text = serde_json::to_string_pretty(payload)
        .map_err(|e| format!("Failed to serialize JSON for {}: {e}", path.display()))?;
    atomic_write_bytes(path, text.as_bytes())
}

/// Write a Standard MIDI File (`.mid`) atomically to disk.
pub fn write_midi_file(
    path: &Path,
    tracks: &[(&str, &[MidiNote])],
    bpm: f32,
    ppq: u16,
) -> Result<(), String> {
    let bytes = build_smf_bytes(tracks, bpm, ppq);
    atomic_write_bytes(path, &bytes)
}

// ---------------------------------------------------------------------------
// Scale-Locked Musical Generators (Drums, Chords, Melody, 808 Bass)
// ---------------------------------------------------------------------------

fn select_progression(genre: &str, bars: u32, rng: &mut DeterministicRng) -> Vec<i32> {
    let profile = genre_profile(genre);
    let idx = rng.range_usize(profile.progressions.len());
    let base = profile.progressions[idx];
    (0..bars as usize).map(|b| base[b % base.len()]).collect()
}

/// 1. Generate genre-authentic drum patterns (kick, snare/clap, dynamic hi-hats & trap/drill rolls)
/// along with exact per-bar kick step positions for 808 bassline lock.
fn build_drum_notes(
    genre: &str,
    bars: u32,
    swing: f32,
    rng: &mut DeterministicRng,
) -> (Vec<MidiNote>, Vec<Vec<u32>>) {
    let mut notes = Vec::with_capacity((bars as usize) * 32);
    let mut kick_steps_per_bar: Vec<Vec<u32>> = Vec::with_capacity(bars as usize);

    let mut add = |bar: u32,
                   step: f32,
                   pitch: u8,
                   vel: f32,
                   length_steps: f32,
                   pan: f32,
                   rng: &mut DeterministicRng| {
        let mut tick = (bar * TICKS_PER_BAR) as i32 + (step * TICKS_PER_STEP as f32).round() as i32;
        if (step - step.round()).abs() < 1e-4 {
            tick += swing_offset_ticks(step.round().max(0.0) as u32, swing) as i32;
        }
        if genre == "lofi" && pitch != GM_KICK {
            tick += rng.range_i32(-3, 4);
        }
        notes.push(MidiNote {
            number: pitch,
            time: tick.max(0) as u32,
            length: ((length_steps * TICKS_PER_STEP as f32).round() as u32).max(4),
            velocity: vel.clamp(0.15, 1.0),
            pan: pan.clamp(0.0, 1.0),
            color: 0,
            slide: false,
            porta: false,
            channel: 9,
        });
    };

    for bar in 0..bars {
        let is_turnaround = (bar + 1 == bars) || (bar % 4 == 3);
        let bar_kicks: Vec<u32>;

        match genre {
            "trap" => {
                bar_kicks = if bar % 2 == 0 {
                    vec![0, 7, 10]
                } else {
                    vec![0, 6, 10, 14]
                };
                for &k in &bar_kicks {
                    let v = rng.uniform_f32(0.92, 1.0);
                    add(bar, k as f32, GM_KICK, v, 0.75, 0.5, rng);
                }
                // Half-time clap + layered snare on beat 3 (step 8)
                add(bar, 8.0, GM_CLAP, 0.96, 0.75, 0.5, rng);
                add(bar, 8.0, GM_SNARE, 0.88, 0.5, 0.5, rng);
                if is_turnaround {
                    add(bar, 15.0, GM_SNARE, 0.72, 0.4, 0.48, rng);
                }
                // Dynamic 8th hi-hats with subtle stereo movement + velocity humanization
                for step in (0..16).step_by(2) {
                    let v = if step % 4 == 0 {
                        rng.uniform_f32(0.68, 0.86)
                    } else {
                        rng.uniform_f32(0.45, 0.66)
                    };
                    let pan = 0.44 + 0.12 * (((step / 2) % 2) as f32);
                    add(bar, step as f32, GM_CLOSED_HAT, v, 0.45, pan, rng);
                }
                // Crisp 1/32 trap hi-hat roll ramp
                let roll_step = if bar % 2 == 0 { 11.0 } else { 14.0 };
                for sub in 0..4u32 {
                    let sf = sub as f32;
                    add(
                        bar,
                        roll_step + sf * 0.5,
                        GM_CLOSED_HAT,
                        0.46 + sf * 0.11,
                        0.3,
                        0.38 + sf * 0.08,
                        rng,
                    );
                }
                add(bar, 6.0, GM_OPEN_HAT, 0.74, 1.0, 0.58, rng);
                if bar % 2 == 1 {
                    add(bar, 14.0, GM_PERC, 0.62, 0.4, 0.35, rng);
                }
            }
            "drill" => {
                bar_kicks = if bar % 2 == 0 {
                    vec![0, 10]
                } else {
                    vec![0, 6, 10]
                };
                for &k in &bar_kicks {
                    let v = rng.uniform_f32(0.94, 1.0);
                    add(bar, k as f32, GM_KICK, v, 0.75, 0.5, rng);
                }
                // Signature UK/NY Drill snare placement: step 8 + step 14 (even) / step 12 (odd)
                add(bar, 8.0, GM_SNARE, 0.95, 0.6, 0.5, rng);
                let second_snare = if bar % 2 == 0 { 14.0 } else { 12.0 };
                add(bar, second_snare, GM_SNARE, 0.92, 0.6, 0.5, rng);
                add(bar, 3.0, GM_RIM, 0.58, 0.35, 0.62, rng);
                // Signature 3-3-2 staggered drill hi-hat bounce
                let drill_hats = [0u32, 3, 6, 8, 11, 14];
                for (idx, &step) in drill_hats.iter().enumerate() {
                    let v = if idx % 3 == 0 {
                        0.82
                    } else {
                        rng.uniform_f32(0.52, 0.72)
                    };
                    let pan = if idx % 2 == 0 { 0.45 } else { 0.57 };
                    add(bar, step as f32, GM_CLOSED_HAT, v, 0.45, pan, rng);
                }
                if is_turnaround {
                    for sub in 0..3u32 {
                        let sf = sub as f32;
                        add(
                            bar,
                            14.5 + sf * 0.5,
                            GM_CLOSED_HAT,
                            0.55 + sf * 0.12,
                            0.25,
                            0.48 + sf * 0.04,
                            rng,
                        );
                    }
                }
                add(bar, 10.0, GM_OPEN_HAT, 0.70, 0.9, 0.60, rng);
            }
            "boombap" => {
                bar_kicks = if bar % 2 == 0 {
                    vec![0, 7, 10]
                } else {
                    vec![0, 2, 7, 10]
                };
                for &k in &bar_kicks {
                    let v = rng.uniform_f32(0.88, 0.98);
                    add(bar, k as f32, GM_KICK, v, 0.8, 0.5, rng);
                }
                add(bar, 4.0, GM_SNARE, 0.95, 0.7, 0.5, rng);
                add(bar, 12.0, GM_SNARE, 0.96, 0.7, 0.5, rng);
                add(bar, 15.0, GM_SNARE, 0.38, 0.4, 0.48, rng);
                for step in (0..16).step_by(2) {
                    let v = if step % 4 == 0 {
                        rng.uniform_f32(0.68, 0.80)
                    } else {
                        rng.uniform_f32(0.46, 0.62)
                    };
                    add(bar, step as f32, GM_CLOSED_HAT, v, 0.5, 0.47, rng);
                }
                if bar % 2 == 1 {
                    add(bar, 14.0, GM_OPEN_HAT, 0.66, 1.0, 0.56, rng);
                }
            }
            "lofi" => {
                bar_kicks = if bar % 2 == 0 {
                    vec![0, 7, 10]
                } else {
                    vec![0, 10]
                };
                for &k in &bar_kicks {
                    let v = rng.uniform_f32(0.74, 0.86);
                    add(bar, k as f32, GM_KICK, v, 0.8, 0.5, rng);
                }
                add(bar, 4.0, GM_RIM, 0.76, 0.6, 0.48, rng);
                add(bar, 4.0, GM_SNARE, 0.58, 0.6, 0.5, rng);
                add(bar, 12.0, GM_SNARE, 0.78, 0.6, 0.5, rng);
                for step in (0..16).step_by(2) {
                    let v = if step % 4 == 0 {
                        rng.uniform_f32(0.48, 0.64)
                    } else {
                        rng.uniform_f32(0.32, 0.46)
                    };
                    add(bar, step as f32, GM_CLOSED_HAT, v, 0.5, 0.54, rng);
                }
                if is_turnaround {
                    add(bar, 14.0, GM_OPEN_HAT, 0.50, 1.2, 0.58, rng);
                }
            }
            "house" => {
                bar_kicks = vec![0, 4, 8, 12];
                for &k in &bar_kicks {
                    add(bar, k as f32, GM_KICK, 0.96, 0.75, 0.5, rng);
                }
                add(bar, 4.0, GM_CLAP, 0.90, 0.6, 0.5, rng);
                add(bar, 12.0, GM_CLAP, 0.92, 0.6, 0.5, rng);
                for step in [2u32, 6, 10, 14] {
                    add(bar, step as f32, GM_OPEN_HAT, 0.80, 1.0, 0.56, rng);
                }
                for step in 0..16u32 {
                    if step % 4 == 1 || step % 4 == 3 {
                        let v = rng.uniform_f32(0.42, 0.58);
                        add(bar, step as f32, GM_CLOSED_HAT, v, 0.35, 0.44, rng);
                    }
                }
                if is_turnaround {
                    add(bar, 15.0, GM_PERC, 0.72, 0.4, 0.38, rng);
                }
            }
            _ => {
                // synthwave
                bar_kicks = if bar % 2 == 0 {
                    vec![0, 4, 8, 12]
                } else {
                    vec![0, 4, 8, 10, 12]
                };
                for &k in &bar_kicks {
                    add(bar, k as f32, GM_KICK, 0.95, 0.75, 0.5, rng);
                }
                add(bar, 4.0, GM_SNARE, 0.96, 1.0, 0.5, rng);
                add(bar, 12.0, GM_SNARE, 0.98, 1.0, 0.5, rng);
                for step in (0..16).step_by(2) {
                    let v = if step % 4 == 0 { 0.76 } else { 0.56 };
                    add(bar, step as f32, GM_CLOSED_HAT, v, 0.5, 0.52, rng);
                }
                if is_turnaround {
                    add(bar, 12.0, GM_MID_TOM, 0.88, 0.75, 0.40, rng);
                    add(bar, 13.0, GM_MID_TOM, 0.84, 0.75, 0.45, rng);
                    add(bar, 14.0, GM_LOW_TOM, 0.90, 0.75, 0.58, rng);
                    add(bar, 15.0, GM_LOW_TOM, 0.92, 0.75, 0.62, rng);
                }
            }
        }

        if bar == 0 {
            add(bar, 0.0, GM_CRASH, 0.76, 2.0, 0.55, rng);
        }

        kick_steps_per_bar.push(bar_kicks);
    }

    notes.sort_by_key(|n| (n.time, n.number));
    (notes, kick_steps_per_bar)
}

/// 2. Generate voice-led scale-locked chord progressions in MIDI 48..=72.
fn build_chord_notes(
    root_pc: u8,
    intervals: &[u8; 7],
    genre: &str,
    bars: u32,
    rng: &mut DeterministicRng,
) -> (Vec<MidiNote>, Vec<i32>) {
    let degrees = select_progression(genre, bars, rng);
    let use_ext = genre_profile(genre).chord_extensions;
    let mut notes = Vec::with_capacity((bars as usize) * 10);

    for (bar_idx, &deg) in degrees.iter().enumerate() {
        let bar = bar_idx as u32;
        let mut chord_degs = vec![deg, deg + 2, deg + 4];
        if use_ext {
            chord_degs.push(deg + 6);
            if genre == "lofi" {
                chord_degs.push(deg + 8);
            }
        }

        let mut voicing: Vec<u8> = Vec::with_capacity(chord_degs.len());
        for (idx, d) in chord_degs.into_iter().enumerate() {
            let oct = if idx == 0 { 3 } else { 4 };
            let raw = degree_to_midi(root_pc, intervals, d, oct) as i32;
            let folded = fold_pitch_range(raw, 48, 72);
            if !voicing.contains(&folded) {
                voicing.push(folded);
            }
        }
        voicing.sort_unstable();

        let bar_start = bar * TICKS_PER_BAR;
        let hits: &[(u32, u32)] = match genre {
            "house" => &[(0, 3), (6, 3), (10, 4)],
            "synthwave" => &[(0, 16)],
            "trap" | "drill" => {
                if bar + 1 == bars {
                    &[(0, 8), (8, 7)]
                } else {
                    &[(0, 15)]
                }
            }
            _ => &[(0, 14)],
        };

        let strum_ticks: u32 = match genre {
            "lofi" | "boombap" => 4,
            "trap" => 2,
            _ => 0,
        };

        for &(step_start, step_len) in hits {
            for (v_idx, &pitch) in voicing.iter().enumerate() {
                let offset = (v_idx as u32) * strum_ticks;
                let t = bar_start + step_start * TICKS_PER_STEP + offset;
                let length = (step_len * TICKS_PER_STEP).saturating_sub(offset).max(12);
                let base_vel = if genre == "lofi" { 0.68 } else { 0.76 };
                let vel =
                    base_vel + rng.uniform_f32(-0.07, 0.07) - (0.02 * v_idx as f32);
                let pan = 0.5 + (v_idx as f32 - voicing.len() as f32 * 0.5) * 0.04;
                notes.push(MidiNote {
                    number: pitch,
                    time: t,
                    length,
                    velocity: vel.clamp(0.35, 0.95),
                    pan: pan.clamp(0.15, 0.85),
                    color: 1,
                    slide: false,
                    porta: false,
                    channel: 0,
                });
            }
        }
    }

    notes.sort_by_key(|n| (n.time, n.number));
    (notes, degrees)
}

/// 3. Generate memorable scale-locked A-A'-B-A'' lead + subtle counter-melody in MIDI 60..=84.
fn build_melody_notes(
    root_pc: u8,
    intervals: &[u8; 7],
    genre: &str,
    bars: u32,
    swing: f32,
    rng: &mut DeterministicRng,
    progression_degrees: &[i32],
) -> Vec<MidiNote> {
    let mut notes = Vec::with_capacity((bars as usize) * 10);

    // (step, length_steps, relative_scale_degree_offset)
    let (motif_a, motif_b): (&[(u32, u32, i32)], &[(u32, u32, i32)]) = match genre {
        "synthwave" => (
            &[
                (0, 2, 0),
                (2, 2, 2),
                (4, 2, 4),
                (6, 2, 2),
                (8, 2, 5),
                (10, 2, 4),
                (12, 2, 2),
                (14, 2, 0),
            ],
            &[
                (0, 2, 4),
                (2, 2, 5),
                (4, 2, 7),
                (6, 2, 5),
                (8, 4, 4),
                (12, 4, 2),
            ],
        ),
        "drill" => (
            &[(0, 3, 0), (3, 3, 2), (6, 2, 1), (8, 4, 4), (12, 3, 2)],
            &[(0, 3, 4), (3, 3, 5), (6, 2, 4), (8, 4, 2), (12, 4, 0)],
        ),
        "lofi" | "boombap" => (
            &[(0, 3, 2), (4, 2, 4), (6, 2, 5), (8, 4, 4), (14, 2, 2)],
            &[(0, 2, 5), (2, 4, 4), (8, 3, 2), (12, 3, 0)],
        ),
        "house" => (
            &[(0, 2, 0), (3, 2, 2), (6, 2, 4), (10, 2, 5), (14, 2, 4)],
            &[(0, 2, 4), (3, 2, 5), (6, 4, 7), (12, 3, 4)],
        ),
        _ => (
            // trap
            &[
                (0, 2, 0),
                (2, 2, 2),
                (4, 4, 4),
                (8, 2, 5),
                (10, 2, 4),
                (12, 3, 2),
            ],
            &[
                (0, 2, 4),
                (2, 2, 5),
                (4, 4, 7),
                (8, 2, 5),
                (10, 2, 4),
                (12, 4, 2),
            ],
        ),
    };

    for bar in 0..bars {
        let chord_deg = progression_degrees[(bar as usize) % progression_degrees.len()];
        let section = bar % 4;
        let motif = if section == 2 { motif_b } else { motif_a };
        let octave_lift = if section == 3 && rng.next_f32() < 0.35 {
            7
        } else {
            0
        };

        for (idx, &(step, length_steps, rel_deg)) in motif.iter().enumerate() {
            let mut deg_shift = rel_deg;
            if section == 1 && idx + 1 == motif.len() {
                deg_shift += 1;
            } else if section == 3 && idx + 1 == motif.len() {
                deg_shift = 0; // Resolve cleanly to bar chord root
            }

            let raw = degree_to_midi(root_pc, intervals, chord_deg + deg_shift + octave_lift, 5);
            let pitch = snap_to_scale(fold_pitch_range(raw as i32, 60, 84), root_pc, intervals);
            let tick = bar * TICKS_PER_BAR
                + step * TICKS_PER_STEP
                + swing_offset_ticks(step, swing);
            let mut vel = if step % 4 == 0 {
                0.80
            } else {
                rng.uniform_f32(0.60, 0.76)
            };
            if genre == "lofi" {
                vel *= 0.85;
            }
            let length = ((length_steps * TICKS_PER_STEP) as f32 * 0.92).round() as u32;
            notes.push(MidiNote {
                number: pitch,
                time: tick,
                length: length.max(8),
                velocity: vel.clamp(0.30, 0.96),
                pan: (0.5 + rng.uniform_f32(-0.08, 0.08)).clamp(0.1, 0.9),
                color: 2,
                slide: false,
                porta: false,
                channel: 1,
            });
        }

        // Subtle scale-locked counter-melody response on bars 2 & 4 (gentle lower harmony)
        if section == 1 || section == 3 {
            let counter_steps: [(u32, u32, i32); 2] = [(6, 4, 2), (12, 4, 4)];
            for &(step, len_steps, rel) in &counter_steps {
                let raw = degree_to_midi(root_pc, intervals, chord_deg + rel, 4);
                let pitch =
                    snap_to_scale(fold_pitch_range(raw as i32, 55, 74), root_pc, intervals);
                let tick = bar * TICKS_PER_BAR
                    + step * TICKS_PER_STEP
                    + swing_offset_ticks(step, swing);
                notes.push(MidiNote {
                    number: pitch,
                    time: tick,
                    length: (len_steps * TICKS_PER_STEP).saturating_sub(6).max(12),
                    velocity: if genre == "lofi" { 0.48 } else { 0.56 },
                    pan: 0.42,
                    color: 2,
                    slide: false,
                    porta: false,
                    channel: 1,
                });
            }
        }
    }

    notes.sort_by_key(|n| (n.time, n.number));
    notes
}

/// 4. Generate scale-locked 808 / bassline locked to kick hits (with FL Studio drill slide notes).
fn build_808_notes(
    root_pc: u8,
    intervals: &[u8; 7],
    genre: &str,
    bars: u32,
    swing: f32,
    rng: &mut DeterministicRng,
    progression_degrees: &[i32],
    kick_steps_per_bar: &[Vec<u32>],
) -> Vec<MidiNote> {
    let mut notes = Vec::with_capacity((bars as usize) * 8);

    for bar in 0..bars {
        let deg = progression_degrees[(bar as usize) % progression_degrees.len()];
        let root_bass = snap_to_scale(
            fold_pitch_range(degree_to_midi(root_pc, intervals, deg, 2) as i32, 28, 48),
            root_pc,
            intervals,
        );
        let fifth_bass = snap_to_scale(
            fold_pitch_range(
                degree_to_midi(root_pc, intervals, deg + 4, 2) as i32,
                28,
                48,
            ),
            root_pc,
            intervals,
        );
        let octave_up = snap_to_scale((root_bass + 12).min(60), root_pc, intervals);
        let bar_start = bar * TICKS_PER_BAR;

        match genre {
            "drill" => {
                let fallback = [0u32, 10];
                let steps: &[u32] = kick_steps_per_bar
                    .get(bar as usize)
                    .map(Vec::as_slice)
                    .unwrap_or(&fallback);
                for (idx, &st) in steps.iter().enumerate() {
                    let next_st = steps.get(idx + 1).copied().unwrap_or(16);
                    let dur = (next_st.saturating_sub(st).max(2) * TICKS_PER_STEP)
                        .saturating_sub(4)
                        .max(12);
                    notes.push(MidiNote {
                        number: root_bass,
                        time: bar_start + st * TICKS_PER_STEP,
                        length: dur,
                        velocity: 0.95,
                        pan: 0.5,
                        color: 3,
                        slide: false,
                        porta: false,
                        channel: 2,
                    });
                }
                // Signature FL Studio Piano Roll drill 808 slide glides on bars 2 & 4 (and bar 1 if bars == 1)
                if bar % 2 == 1 || bars == 1 {
                    notes.push(MidiNote {
                        number: octave_up,
                        time: bar_start + 13 * TICKS_PER_STEP,
                        length: 12,
                        velocity: 0.92,
                        pan: 0.5,
                        color: 3,
                        slide: true,
                        porta: false,
                        channel: 2,
                    });
                    let slide_target = snap_to_scale(
                        degree_to_midi(root_pc, intervals, deg + 2, 3).min(64),
                        root_pc,
                        intervals,
                    );
                    notes.push(MidiNote {
                        number: slide_target,
                        time: bar_start + 14 * TICKS_PER_STEP + 12,
                        length: 10,
                        velocity: 0.90,
                        pan: 0.5,
                        color: 3,
                        slide: true,
                        porta: false,
                        channel: 2,
                    });
                }
            }
            "trap" => {
                let fallback = [0u32, 7, 10];
                let steps: &[u32] = kick_steps_per_bar
                    .get(bar as usize)
                    .map(Vec::as_slice)
                    .unwrap_or(&fallback);
                for (idx, &st) in steps.iter().enumerate() {
                    let next_st = steps.get(idx + 1).copied().unwrap_or(16);
                    let dur = (next_st.saturating_sub(st).max(2) * TICKS_PER_STEP)
                        .saturating_sub(4)
                        .max(12);
                    let pitch = if bar + 1 == bars && idx + 1 == steps.len() {
                        if rng.next_f32() < 0.5 {
                            octave_up
                        } else {
                            fifth_bass
                        }
                    } else {
                        root_bass
                    };
                    notes.push(MidiNote {
                        number: pitch,
                        time: bar_start + st * TICKS_PER_STEP,
                        length: dur,
                        velocity: if idx == 0 { 0.96 } else { 0.90 },
                        pan: 0.5,
                        color: 3,
                        slide: false,
                        porta: false,
                        channel: 2,
                    });
                }
            }
            "house" => {
                let pattern = [
                    (0u32, 2u32, root_bass),
                    (3, 2, root_bass),
                    (6, 2, octave_up),
                    (8, 2, root_bass),
                    (11, 2, fifth_bass),
                    (14, 2, octave_up),
                ];
                for &(st, ln, p) in &pattern {
                    notes.push(MidiNote {
                        number: p,
                        time: bar_start + st * TICKS_PER_STEP + swing_offset_ticks(st, swing),
                        length: (ln * TICKS_PER_STEP).saturating_sub(4).max(12),
                        velocity: 0.88,
                        pan: 0.5,
                        color: 3,
                        slide: false,
                        porta: false,
                        channel: 2,
                    });
                }
            }
            "synthwave" => {
                for st in (0..16u32).step_by(2) {
                    let p = if st == 14 && bar % 2 == 1 {
                        octave_up
                    } else {
                        root_bass
                    };
                    notes.push(MidiNote {
                        number: p,
                        time: bar_start + st * TICKS_PER_STEP,
                        length: ((TICKS_PER_STEP as f32) * 1.75).round() as u32,
                        velocity: if st % 4 == 0 { 0.90 } else { 0.78 },
                        pan: 0.5,
                        color: 3,
                        slide: false,
                        porta: false,
                        channel: 2,
                    });
                }
            }
            _ => {
                // boombap / lofi
                let pattern = [
                    (0u32, 6u32, root_bass),
                    (7, 3, fifth_bass),
                    (10, 5, root_bass),
                ];
                let vel = if genre == "boombap" { 0.84 } else { 0.76 };
                for &(st, ln, p) in &pattern {
                    notes.push(MidiNote {
                        number: p,
                        time: bar_start + st * TICKS_PER_STEP + swing_offset_ticks(st, swing),
                        length: (ln * TICKS_PER_STEP).saturating_sub(4).max(12),
                        velocity: vel,
                        pan: 0.5,
                        color: 3,
                        slide: false,
                        porta: false,
                        channel: 2,
                    });
                }
            }
        }
    }

    notes.sort_by_key(|n| (n.time, n.number));
    notes
}

// ---------------------------------------------------------------------------
// 1-Click Embedded FL Studio Script Installer
// ---------------------------------------------------------------------------

/// Summary returned after installing `device_AetherBridge.py` and `aether_apply.pyscript`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FlInstallResult {
    pub settings_dir: PathBuf,
    pub bridge_script_path: PathBuf,
    pub pianoroll_script_path: PathBuf,
    pub fl_detected: bool,
    pub summary: String,
}

impl fmt::Display for FlInstallResult {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.summary)
    }
}

fn candidate_fl_settings_dirs() -> Vec<PathBuf> {
    let mut candidates = Vec::with_capacity(4);
    if let Ok(override_dir) = std::env::var("AETHER_FL_SETTINGS_DIR") {
        let trimmed = override_dir.trim();
        if !trimmed.is_empty() {
            candidates.push(PathBuf::from(trimmed));
        }
    }
    if let Some(docs) = dirs::document_dir() {
        candidates.push(docs.join("Image-Line").join("FL Studio").join("Settings"));
    }
    if let Some(home) = dirs::home_dir() {
        let std_docs = home
            .join("Documents")
            .join("Image-Line")
            .join("FL Studio")
            .join("Settings");
        if !candidates.contains(&std_docs) {
            candidates.push(std_docs);
        }
        let onedrive_docs = home
            .join("OneDrive")
            .join("Documents")
            .join("Image-Line")
            .join("FL Studio")
            .join("Settings");
        if !candidates.contains(&onedrive_docs) {
            candidates.push(onedrive_docs);
        }
    } else if let Ok(profile) = std::env::var("USERPROFILE") {
        let trimmed = profile.trim();
        if !trimmed.is_empty() {
            let p = PathBuf::from(trimmed);
            candidates.push(
                p.join("Documents")
                    .join("Image-Line")
                    .join("FL Studio")
                    .join("Settings"),
            );
            candidates.push(
                p.join("OneDrive")
                    .join("Documents")
                    .join("Image-Line")
                    .join("FL Studio")
                    .join("Settings"),
            );
        }
    }
    candidates
}

/// Auto-detect an existing FL Studio User Data `Settings` directory on disk, if present.
pub fn detect_fl_settings_dir() -> Option<PathBuf> {
    candidate_fl_settings_dirs()
        .into_iter()
        .find(|dir| dir.is_dir())
}

/// Install the embedded FL Studio MIDI Bridge (`device_AetherBridge.py`) and Piano Roll
/// Script (`aether_apply.pyscript`) cleanly from `Aether.exe` with zero external files.
///
/// - When `custom_dir` is `Some(dir)`: installs directly into `<dir>/Hardware/AetherBridge/`
///   and `<dir>/Piano roll scripts/Aether/` (or `<dir>/Settings/...` if `<dir>/Settings` exists).
/// - When `custom_dir` is `None`: auto-detects `%USERPROFILE%\Documents\Image-Line\FL Studio\Settings`
///   (including OneDrive Documents on Windows 11) and creates target folders if needed.
pub fn install_fl_scripts(custom_dir: Option<&Path>) -> Result<FlInstallResult, String> {
    let (settings_dir, fl_detected) = match custom_dir {
        Some(dir) => {
            let settings_sub = dir.join("Settings");
            if settings_sub.is_dir() {
                (settings_sub, true)
            } else {
                (dir.to_path_buf(), dir.is_dir())
            }
        }
        None => {
            if let Some(existing) = detect_fl_settings_dir() {
                (existing, true)
            } else {
                let fallback = candidate_fl_settings_dirs()
                    .into_iter()
                    .next()
                    .ok_or_else(|| {
                        "Could not resolve user Documents directory for FL Studio script installation"
                            .to_string()
                    })?;
                (fallback, false)
            }
        }
    };

    let bridge_script_path = settings_dir
        .join("Hardware")
        .join("AetherBridge")
        .join("device_AetherBridge.py");
    let pianoroll_script_path = settings_dir
        .join("Piano roll scripts")
        .join("Aether")
        .join("aether_apply.pyscript");

    atomic_write_bytes(&bridge_script_path, EMBEDDED_AETHER_BRIDGE_PY.as_bytes())?;
    atomic_write_bytes(
        &pianoroll_script_path,
        EMBEDDED_AETHER_APPLY_PYSCRIPT.as_bytes(),
    )?;

    let summary = format!(
        "Installed Aether FL Studio scripts into {} (bridge: {}, pianoroll: {})",
        settings_dir.display(),
        bridge_script_path.display(),
        pianoroll_script_path.display()
    );

    Ok(FlInstallResult {
        settings_dir,
        bridge_script_path,
        pianoroll_script_path,
        fl_detected,
        summary,
    })
}

// ---------------------------------------------------------------------------
// Native Windows WinMM MIDI Output Fast-Path (`#[cfg(windows)]` + mock)
// ---------------------------------------------------------------------------

#[cfg(windows)]
mod midi_out {
    use super::DEFAULT_MIDI_PORT_HINTS;
    use windows::Win32::Media::Audio::{
        midiOutClose, midiOutGetDevCapsW, midiOutGetNumDevs, midiOutOpen, midiOutShortMsg,
        CALLBACK_NULL, HMIDIOUT, MIDIOUTCAPSW,
    };

    pub struct NativeMidiOut {
        handle: HMIDIOUT,
        pub port_name: String,
    }

    // SAFETY: WinMM `HMIDIOUT` handle is only accessed under an explicit `Mutex<Option<NativeMidiOut>>`.
    unsafe impl Send for NativeMidiOut {}

    impl Drop for NativeMidiOut {
        fn drop(&mut self) {
            if !self.handle.is_invalid() {
                unsafe {
                    let _ = midiOutClose(self.handle);
                }
            }
        }
    }

    pub fn list_output_ports() -> Vec<(u32, String)> {
        let count = unsafe { midiOutGetNumDevs() };
        let mut ports = Vec::with_capacity(count as usize);
        for dev_id in 0..count {
            let mut caps = MIDIOUTCAPSW::default();
            let rc = unsafe {
                midiOutGetDevCapsW(
                    dev_id as usize,
                    &mut caps,
                    std::mem::size_of::<MIDIOUTCAPSW>() as u32,
                )
            };
            if rc == 0 {
                // Copy fixed array out of `#[repr(C, packed(1))]` struct to avoid unaligned reference.
                let raw_name: [u16; 32] = caps.szPname;
                let nul_pos = raw_name.iter().position(|&c| c == 0).unwrap_or(raw_name.len());
                let name = String::from_utf16_lossy(&raw_name[..nul_pos])
                    .trim()
                    .to_string();
                ports.push((dev_id, name));
            }
        }
        ports
    }

    pub fn open_preferred_port() -> Option<NativeMidiOut> {
        let ports = list_output_ports();
        for hint in DEFAULT_MIDI_PORT_HINTS {
            let hint_lower = hint.to_ascii_lowercase();
            if let Some((dev_id, name)) = ports
                .iter()
                .find(|(_, n)| n.to_ascii_lowercase().contains(&hint_lower))
            {
                let mut handle = HMIDIOUT(std::ptr::null_mut());
                let rc = unsafe { midiOutOpen(&mut handle, *dev_id, 0, 0, CALLBACK_NULL) };
                if rc == 0 && !handle.is_invalid() {
                    return Some(NativeMidiOut {
                        handle,
                        port_name: name.clone(),
                    });
                }
            }
        }
        None
    }

    pub fn send_cc(port: &NativeMidiOut, channel: u8, cc: u8, value: u8) -> bool {
        let status: u32 = 0xB0 | ((channel & 0x0F) as u32);
        let dw_msg: u32 =
            status | (((cc & 0x7F) as u32) << 8) | (((value & 0x7F) as u32) << 16);
        unsafe { midiOutShortMsg(port.handle, dw_msg) == 0 }
    }
}

#[cfg(not(windows))]
mod midi_out {
    pub struct NativeMidiOut {
        pub port_name: String,
    }

    pub fn list_output_ports() -> Vec<(u32, String)> {
        Vec::new()
    }

    pub fn open_preferred_port() -> Option<NativeMidiOut> {
        None
    }

    pub fn send_cc(_port: &NativeMidiOut, _channel: u8, _cc: u8, _value: u8) -> bool {
        false
    }
}

// ---------------------------------------------------------------------------
// FL Studio Engine & Atomic Dropbox RPC Bridge (`device_AetherBridge.py`)
// ---------------------------------------------------------------------------

fn unix_now_secs() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

/// Resolve the shared FL Studio RPC dropbox directory matching `device_AetherBridge.py`
/// (`AETHER_FL_RPC_DIR` -> `TEMP` -> `TMP` -> `std::env::temp_dir()`).
pub fn resolve_fl_rpc_dir() -> PathBuf {
    for key in ["AETHER_FL_RPC_DIR", "TEMP", "TMP"] {
        if let Ok(val) = std::env::var(key) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                let p = PathBuf::from(trimmed);
                if p.is_dir() {
                    return p;
                }
            }
        }
    }
    std::env::temp_dir()
}

/// Stem file entry inside a generated full beat bundle manifest.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StemManifestEntry {
    pub track_name: String,
    pub note_count: usize,
    pub midi_path: String,
    pub pianoroll_json_path: String,
}

/// Full 4-stem beat bundle manifest written alongside `.mid` and `.json` files.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BeatBundleManifest {
    pub ok: bool,
    pub genre: String,
    pub root: String,
    pub scale: String,
    pub bpm: f32,
    pub bars: u32,
    pub seed: u64,
    pub progression_degrees: Vec<i32>,
    pub kick_steps_per_bar: Vec<Vec<u32>>,
    pub output_dir: String,
    pub combined_midi_path: String,
    pub staged_pianoroll_path: String,
    pub stems: BTreeMap<String, StemManifestEntry>,
    pub pattern_map: BTreeMap<String, u32>,
    pub mixer_map: BTreeMap<String, u32>,
}

/// Native Pure-Rust FL Studio beat engine, atomic JSON RPC dropbox bridge, and WinMM CC sender.
#[derive(Clone)]
pub struct FlStudioEngine {
    rpc_dir: PathBuf,
    beats_dir: PathBuf,
    midi_port: Arc<Mutex<Option<midi_out::NativeMidiOut>>>,
}

impl Default for FlStudioEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl FlStudioEngine {
    /// Construct a new `FlStudioEngine` pointing at the system's FL Studio RPC dropbox
    /// (`%TEMP%`) and auto-probing for an available `AetherBridge` / `loopMIDI` WinMM port.
    pub fn new() -> Self {
        let rpc_dir = resolve_fl_rpc_dir();
        let beats_dir = rpc_dir.join("aether_beats");
        let port = midi_out::open_preferred_port();
        Self {
            rpc_dir,
            beats_dir,
            midi_port: Arc::new(Mutex::new(port)),
        }
    }

    /// Construct a `FlStudioEngine` scoped to a specific dropbox directory (ideal for tests).
    pub fn with_rpc_dir(rpc_dir: PathBuf) -> Self {
        let beats_dir = rpc_dir.join("aether_beats");
        Self {
            rpc_dir,
            beats_dir,
            midi_port: Arc::new(Mutex::new(None)),
        }
    }

    /// Construct a `FlStudioEngine` with explicit RPC dropbox and beat output directories.
    pub fn with_dirs(rpc_dir: PathBuf, beats_dir: PathBuf) -> Self {
        Self {
            rpc_dir,
            beats_dir,
            midi_port: Arc::new(Mutex::new(None)),
        }
    }

    /// Shared dropbox directory (`%TEMP%` by default).
    pub fn rpc_dir(&self) -> &Path {
        &self.rpc_dir
    }

    /// Beat output directory (`%TEMP%\aether_beats` by default).
    pub fn beats_dir(&self) -> &Path {
        &self.beats_dir
    }

    /// Path to `aether_fl_rpc.json`.
    pub fn request_path(&self) -> PathBuf {
        self.rpc_dir.join(RPC_REQUEST_FILENAME)
    }

    /// Path to `aether_fl_rpc_resp.json`.
    pub fn response_path(&self) -> PathBuf {
        self.rpc_dir.join(RPC_RESPONSE_FILENAME)
    }

    /// Path to `aether_fl_heartbeat.json`.
    pub fn heartbeat_path(&self) -> PathBuf {
        self.rpc_dir.join(RPC_HEARTBEAT_FILENAME)
    }

    /// Path to `aether_pianoroll_score.json`.
    pub fn pianoroll_score_path(&self) -> PathBuf {
        self.rpc_dir.join(PIANOROLL_SCORE_FILENAME)
    }

    /// Auto-installs `device_AetherBridge.py` and `aether_apply.pyscript` into
    /// `%USERPROFILE%\Documents\Image-Line\FL Studio\Settings\...` when FL Studio's folder exists.
    pub fn ensure_scripts_installed(&self) -> Result<(), String> {
        if let Some(settings_dir) = detect_fl_settings_dir() {
            install_fl_scripts(Some(&settings_dir))?;
        }
        Ok(())
    }

    /// Return the name of the currently connected WinMM virtual MIDI output port, if any.
    pub fn midi_port_name(&self) -> Option<String> {
        let guard = self.midi_port.lock().unwrap_or_else(|e| e.into_inner());
        guard.as_ref().map(|p| p.port_name.clone())
    }

    /// List all WinMM MIDI output ports discovered on the host.
    pub fn list_midi_ports() -> Vec<String> {
        midi_out::list_output_ports()
            .into_iter()
            .map(|(_, name)| name)
            .collect()
    }

    fn read_fresh_heartbeat(&self) -> Option<Value> {
        let path = self.heartbeat_path();
        if !path.is_file() {
            return None;
        }
        let text = fs::read_to_string(&path).ok()?;
        let data: Value = serde_json::from_str(&text).ok()?;
        let ts = data.get("timestamp")?.as_f64()?;
        let age = unix_now_secs() - ts;
        if (-5.0..=HEARTBEAT_FRESH_SECS).contains(&age) {
            Some(data)
        } else {
            None
        }
    }

    /// True if either a fresh `device_AetherBridge.py` heartbeat (`<6s` old) is present
    /// or a virtual MIDI port (`AetherBridge` / `loopMIDI`) is open.
    pub fn is_bridge_connected(&self) -> bool {
        self.midi_port_name().is_some() || self.read_fresh_heartbeat().is_some()
    }

    /// Reads `%TEMP%\aether_fl_heartbeat.json` (fresh if `<6s` old) + detected WinMM MIDI port.
    pub fn get_status(&self) -> FlStatus {
        let midi_port = self.midi_port_name();
        let mut status = FlStatus {
            bridge_active: midi_port.is_some(),
            midi_port,
            ..FlStatus::default()
        };

        if let Some(hb) = self.read_fresh_heartbeat() {
            status.bridge_active = true;
            if let Some(in_fl) = hb.get("in_fl_studio").and_then(Value::as_bool) {
                status.in_fl_studio = in_fl;
            }
            if let Some(st) = hb.get("status").and_then(Value::as_object) {
                if let Some(v) = st.get("in_fl_studio").and_then(Value::as_bool) {
                    status.in_fl_studio = v;
                }
                if let Some(v) = st.get("is_playing").and_then(Value::as_bool) {
                    status.is_playing = v;
                }
                if let Some(v) = st.get("is_recording").and_then(Value::as_bool) {
                    status.is_recording = v;
                }
                if let Some(v) = st.get("bpm").and_then(Value::as_f64) {
                    status.bpm = Some(v as f32);
                }
                if let Some(v) = st.get("loop_mode").and_then(Value::as_str) {
                    status.loop_mode = Some(v.to_string());
                }
                if let Some(v) = st.get("pattern_number").and_then(Value::as_u64) {
                    status.pattern_number = Some(v as u32);
                }
                if let Some(v) = st.get("pattern_name").and_then(Value::as_str) {
                    status.pattern_name = Some(v.to_string());
                }
                if let Some(v) = st.get("channel_count").and_then(Value::as_u64) {
                    status.channel_count = Some(v as u32);
                }
                if let Some(v) = st.get("selected_channel").and_then(Value::as_u64) {
                    status.selected_channel = Some(v as u32);
                }
                if let Some(v) = st.get("mixer_track").and_then(Value::as_u64) {
                    status.mixer_track = Some(v as u32);
                }
                if let Some(v) = st.get("fl_version").and_then(Value::as_str) {
                    status.fl_version = Some(v.to_string());
                }
            }
        }

        status
    }

    /// Send a direct WinMM MIDI Control Change (CC) short message if a virtual MIDI port is open.
    pub fn send_cc(&self, cc: u8, value: u8, channel: u8) -> Value {
        let cc_clamped = cc.min(127);
        let val_clamped = value.min(127);
        let ch_clamped = channel.min(15);

        let sent = {
            let guard = self.midi_port.lock().unwrap_or_else(|e| e.into_inner());
            match guard.as_ref() {
                Some(port) => midi_out::send_cc(port, ch_clamped, cc_clamped, val_clamped),
                None => false,
            }
        };

        json!({
            "ok": true,
            "control": cc_clamped,
            "value": val_clamped,
            "channel": ch_clamped,
            "sent_via_midi": sent,
            "mode": if sent { "midi" } else { "offline_mock" },
        })
    }

    fn ring_midi_doorbell(&self) -> bool {
        let guard = self.midi_port.lock().unwrap_or_else(|e| e.into_inner());
        match guard.as_ref() {
            Some(port) => midi_out::send_cc(port, 0, CC_DOORBELL, 127),
            None => false,
        }
    }

    /// Atomically stage a `FlPianoRollPayload` to `%TEMP%\aether_pianoroll_score.json`
    /// for `fl_scripts/aether_apply.pyscript`.
    pub fn stage_pianoroll_payload(&self, payload: &FlPianoRollPayload) -> Result<PathBuf, String> {
        let target = self.pianoroll_score_path();
        atomic_write_json(&target, payload)?;
        Ok(target)
    }

    /// Atomically stage an existing score JSON file to `%TEMP%\aether_pianoroll_score.json`.
    pub fn stage_pianoroll_file(&self, score_path: &Path) -> Result<(PathBuf, usize), String> {
        if !score_path.is_file() {
            return Err(format!(
                "Score JSON file not found: {}",
                score_path.display()
            ));
        }
        let raw = fs::read(score_path)
            .map_err(|e| format!("Failed to read score JSON {}: {e}", score_path.display()))?;
        let parsed: Value = serde_json::from_slice(&raw)
            .map_err(|e| format!("Invalid score JSON {}: {e}", score_path.display()))?;
        let note_count = parsed
            .get("notes")
            .and_then(Value::as_array)
            .map(Vec::len)
            .unwrap_or(0);
        let target = self.pianoroll_score_path();
        if score_path != target {
            atomic_write_bytes(&target, &raw)?;
        }
        Ok((target, note_count))
    }

    /// Normalize & sanitize RPC parameters so they match `fl_scripts/device_AetherBridge.py`.
    fn normalize_rpc_params(command: &str, params: Value) -> Value {
        let mut map = match params {
            Value::Object(m) => m,
            _ => Map::new(),
        };

        match command {
            "set_tempo" => {
                let bpm = map
                    .get("bpm")
                    .and_then(Value::as_f64)
                    .unwrap_or(140.0)
                    .clamp(10.0, 522.0);
                map.insert("bpm".to_string(), json!(bpm));
            }
            "select_pattern" => {
                let pat = map
                    .get("pattern")
                    .and_then(Value::as_u64)
                    .unwrap_or(1)
                    .clamp(1, 999);
                map.insert("pattern".to_string(), json!(pat));
            }
            "set_mixer_volume" => {
                let track = map
                    .get("track")
                    .and_then(Value::as_u64)
                    .unwrap_or(0)
                    .clamp(0, 125);
                let vol = map
                    .get("volume")
                    .and_then(Value::as_f64)
                    .unwrap_or(0.8)
                    .clamp(0.0, 1.0);
                map.insert("track".to_string(), json!(track));
                map.insert("volume".to_string(), json!(vol));
            }
            "set_mixer_pan" => {
                let track = map
                    .get("track")
                    .and_then(Value::as_u64)
                    .unwrap_or(0)
                    .clamp(0, 125);
                let pan = map
                    .get("pan")
                    .and_then(Value::as_f64)
                    .unwrap_or(0.0)
                    .clamp(-1.0, 1.0);
                map.insert("track".to_string(), json!(track));
                map.insert("pan".to_string(), json!(pan));
            }
            "mute_track" => {
                let track = map
                    .get("track")
                    .and_then(Value::as_u64)
                    .unwrap_or(1)
                    .clamp(0, 125);
                let muted = map.get("muted").and_then(Value::as_bool).unwrap_or(true);
                map.insert("track".to_string(), json!(track));
                map.insert("muted".to_string(), json!(muted));
            }
            "solo_track" => {
                let track = map
                    .get("track")
                    .and_then(Value::as_u64)
                    .unwrap_or(1)
                    .clamp(0, 125);
                let solo = map.get("solo").and_then(Value::as_bool).unwrap_or(true);
                map.insert("track".to_string(), json!(track));
                map.insert("solo".to_string(), json!(solo));
            }
            "route_channel" => {
                let ch = map.get("channel").and_then(Value::as_u64).unwrap_or(0);
                let track = map
                    .get("mixer_track")
                    .and_then(Value::as_u64)
                    .unwrap_or(1)
                    .clamp(0, 125);
                map.insert("channel".to_string(), json!(ch));
                map.insert("mixer_track".to_string(), json!(track));
            }
            "focus_window" => {
                let win = map
                    .get("window")
                    .and_then(Value::as_str)
                    .unwrap_or("pianoroll")
                    .trim()
                    .to_ascii_lowercase();
                map.insert("window".to_string(), json!(win));
            }
            _ => {}
        }

        Value::Object(map)
    }

    fn handle_stage_pianoroll_command(&self, params: &Value) -> Result<Value, String> {
        if let Some(payload_val) = params.get("payload") {
            if payload_val.is_object() {
                let target = self.pianoroll_score_path();
                atomic_write_json(&target, payload_val)?;
                let note_count = payload_val
                    .get("notes")
                    .and_then(Value::as_array)
                    .map(Vec::len)
                    .unwrap_or(0);
                return Ok(json!({
                    "ok": true,
                    "staged_path": target.to_string_lossy(),
                    "note_count": note_count,
                    "next_step": "Open FL Studio Piano Roll (F7) -> Tools -> Scripting -> Aether -> aether_apply"
                }));
            }
        }
        if let Some(score_path) = params.get("score_path").and_then(Value::as_str) {
            let (target, note_count) = self.stage_pianoroll_file(Path::new(score_path))?;
            return Ok(json!({
                "ok": true,
                "staged_path": target.to_string_lossy(),
                "source_path": score_path,
                "note_count": note_count,
                "next_step": "Open FL Studio Piano Roll (F7) -> Tools -> Scripting -> Aether -> aether_apply"
            }));
        }
        Err("stage_pianoroll_score requires either 'payload' object or 'score_path' string".into())
    }

    fn write_rpc_request(
        &self,
        cmd_norm: &str,
        params: Value,
    ) -> Result<(String, Value, bool, PathBuf), String> {
        let req_id = Uuid::new_v4().simple().to_string()[..12].to_string();
        let normalized_params = Self::normalize_rpc_params(cmd_norm, params);
        let payload = json!({
            "request_id": req_id,
            "command": cmd_norm,
            "params": normalized_params,
            "timestamp": unix_now_secs(),
        });
        let req_path = self.request_path();
        atomic_write_json(&req_path, &payload)?;
        let doorbell = self.ring_midi_doorbell();
        Ok((req_id, normalized_params, doorbell, req_path))
    }

    fn try_read_matching_response(&self, req_id: &str) -> Option<Value> {
        let resp_path = self.response_path();
        if !resp_path.is_file() {
            return None;
        }
        let text = fs::read_to_string(&resp_path).ok()?;
        let resp: Value = serde_json::from_str(&text).ok()?;
        if resp.get("request_id").and_then(Value::as_str) == Some(req_id) {
            Some(resp)
        } else {
            None
        }
    }

    /// Synchronous atomic JSON RPC + optional WinMM MIDI CC dispatch.
    pub fn send_command_sync(
        &self,
        command: &str,
        params: Value,
        cc: Option<u8>,
        value: Option<u8>,
        channel: Option<u8>,
    ) -> Result<Value, String> {
        let cmd_norm = command.trim().to_ascii_lowercase();

        if let Some(control) = cc {
            let cc_res = self.send_cc(control, value.unwrap_or(0), channel.unwrap_or(0));
            if cmd_norm.is_empty() || cmd_norm == "cc" || cmd_norm == "midi_cc" {
                return Ok(cc_res);
            }
        }

        if cmd_norm == "stage_pianoroll_score" {
            return self.handle_stage_pianoroll_command(&params);
        }

        if cmd_norm == "get_status" && !self.is_bridge_connected() {
            let st = self.get_status();
            return Ok(json!({
                "ok": true,
                "mode": "offline_dropbox",
                "dropbox_dir": self.rpc_dir.to_string_lossy(),
                "fl_status": st,
            }));
        }

        let (req_id, norm_params, doorbell, req_path) =
            self.write_rpc_request(&cmd_norm, params)?;
        let hb_alive = self.read_fresh_heartbeat().is_some();
        let timeout = if doorbell || hb_alive {
            Duration::from_millis(320)
        } else {
            Duration::from_millis(15)
        };

        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if let Some(resp) = self.try_read_matching_response(&req_id) {
                return Ok(json!({
                    "ok": resp.get("ok").and_then(Value::as_bool).unwrap_or(true),
                    "mode": if doorbell { "midi+rpc" } else { "rpc_live" },
                    "request_id": req_id,
                    "command": cmd_norm,
                    "response": resp.get("result").cloned().unwrap_or(resp),
                }));
            }
            std::thread::sleep(Duration::from_millis(5));
        }

        Ok(json!({
            "ok": true,
            "mode": if doorbell { "midi+rpc_queued" } else { "dropbox_queued" },
            "bridge_live": doorbell || hb_alive,
            "request_id": req_id,
            "command": cmd_norm,
            "params": norm_params,
            "request_path": req_path.to_string_lossy(),
        }))
    }

    /// Sends an atomic JSON RPC request (`%TEMP%\aether_fl_rpc.json` -> `aether_fl_rpc_resp.json`)
    /// + optional WinMM `midiOutShortMsg` CC 119=127 doorbell (or direct MIDI CC when `cc` is `Some`).
    pub async fn send_command(
        &self,
        command: &str,
        params: Value,
        cc: Option<u8>,
        value: Option<u8>,
        channel: Option<u8>,
    ) -> Result<Value, String> {
        let cmd_norm = command.trim().to_ascii_lowercase();

        if let Some(control) = cc {
            let cc_res = self.send_cc(control, value.unwrap_or(0), channel.unwrap_or(0));
            if cmd_norm.is_empty() || cmd_norm == "cc" || cmd_norm == "midi_cc" {
                return Ok(cc_res);
            }
        }

        if cmd_norm == "stage_pianoroll_score" {
            return self.handle_stage_pianoroll_command(&params);
        }

        if cmd_norm == "get_status" && !self.is_bridge_connected() {
            let st = self.get_status();
            return Ok(json!({
                "ok": true,
                "mode": "offline_dropbox",
                "dropbox_dir": self.rpc_dir.to_string_lossy(),
                "fl_status": st,
            }));
        }

        let (req_id, norm_params, doorbell, req_path) =
            self.write_rpc_request(&cmd_norm, params)?;
        let hb_alive = self.read_fresh_heartbeat().is_some();
        let timeout = if doorbell || hb_alive {
            Duration::from_millis(320)
        } else {
            Duration::from_millis(15)
        };

        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if let Some(resp) = self.try_read_matching_response(&req_id) {
                return Ok(json!({
                    "ok": resp.get("ok").and_then(Value::as_bool).unwrap_or(true),
                    "mode": if doorbell { "midi+rpc" } else { "rpc_live" },
                    "request_id": req_id,
                    "command": cmd_norm,
                    "response": resp.get("result").cloned().unwrap_or(resp),
                }));
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }

        Ok(json!({
            "ok": true,
            "mode": if doorbell { "midi+rpc_queued" } else { "dropbox_queued" },
            "bridge_live": doorbell || hb_alive,
            "request_id": req_id,
            "command": cmd_norm,
            "params": norm_params,
            "request_path": req_path.to_string_lossy(),
        }))
    }

    // -- Typed RPC Convenience Helpers matching `device_AetherBridge.py` --

    pub fn set_tempo_sync(&self, bpm: f32) -> Result<Value, String> {
        self.send_command_sync("set_tempo", json!({"bpm": bpm.clamp(10.0, 522.0)}), None, None, None)
    }

    pub fn play_sync(&self) -> Result<Value, String> {
        self.send_command_sync("play", json!({}), None, None, None)
    }

    pub fn stop_sync(&self) -> Result<Value, String> {
        self.send_command_sync("stop", json!({}), None, None, None)
    }

    pub fn select_pattern_sync(&self, pattern: u32, name: Option<&str>) -> Result<Value, String> {
        let mut params = json!({"pattern": pattern.clamp(1, 999)});
        if let Some(n) = name.filter(|s| !s.trim().is_empty()) {
            params["name"] = json!(n);
        }
        self.send_command_sync("select_pattern", params, None, None, None)
    }

    pub fn set_mixer_volume_sync(&self, track: u32, volume: f32) -> Result<Value, String> {
        self.send_command_sync(
            "set_mixer_volume",
            json!({"track": track.min(125), "volume": volume.clamp(0.0, 1.0)}),
            None,
            None,
            None,
        )
    }

    pub fn mute_track_sync(&self, track: u32, muted: bool) -> Result<Value, String> {
        self.send_command_sync(
            "mute_track",
            json!({"track": track.min(125), "muted": muted}),
            None,
            None,
            None,
        )
    }

    pub fn route_channel_sync(&self, channel: u32, mixer_track: u32) -> Result<Value, String> {
        self.send_command_sync(
            "route_channel",
            json!({"channel": channel, "mixer_track": mixer_track.min(125)}),
            None,
            None,
            None,
        )
    }

    pub fn focus_window_sync(&self, window: &str) -> Result<Value, String> {
        self.send_command_sync("focus_window", json!({"window": window}), None, None, None)
    }

    // -----------------------------------------------------------------------
    // Core Beat Generation Pipeline (Shared by Sync & Async Entrypoints)
    // -----------------------------------------------------------------------

    fn generate_beat_files(
        &self,
        req: &FlBeatRequest,
    ) -> Result<(FlBeatResult, Vec<(String, Value)>), String> {
        let norm_genre = normalize_genre(&req.genre)?;
        let (norm_root, root_pc) = normalize_root(&req.root_key)?;
        let (norm_scale, intervals) = normalize_scale(&req.scale)?;
        let norm_stem = normalize_stem(&req.stem)?;
        let profile = genre_profile(norm_genre);

        let eff_bpm = req
            .bpm
            .unwrap_or(profile.default_bpm)
            .clamp(40.0, 240.0);
        let eff_bars = req.bars.clamp(1, 64);
        let seed = req.seed.unwrap_or(42);

        // Deterministic per-stem RNGs ensure single-stem requests stay 100% harmonically
        // and rhythmically synced with the full 4-stem bundle for the same seed!
        let mut rng_drums = DeterministicRng::new(seed);
        let mut rng_chords = DeterministicRng::new(seed.wrapping_add(17));
        let mut rng_melody = DeterministicRng::new(seed.wrapping_add(101));
        let mut rng_808 = DeterministicRng::new(seed.wrapping_add(202));

        let (drum_notes, kick_steps) =
            build_drum_notes(norm_genre, eff_bars, profile.swing, &mut rng_drums);
        let (chord_notes, degrees) =
            build_chord_notes(root_pc, intervals, norm_genre, eff_bars, &mut rng_chords);
        let melody_notes = build_melody_notes(
            root_pc,
            intervals,
            norm_genre,
            eff_bars,
            profile.swing,
            &mut rng_melody,
            &degrees,
        );
        let bass_notes = build_808_notes(
            root_pc,
            intervals,
            norm_genre,
            eff_bars,
            profile.swing,
            &mut rng_808,
            &degrees,
            &kick_steps,
        );

        let safe_root = norm_root.replace('#', "s");
        let tag = format!(
            "{}_{}_{}_{}bpm",
            norm_genre,
            safe_root,
            norm_scale,
            eff_bpm.round() as u32
        );

        fs::create_dir_all(&self.beats_dir).map_err(|e| {
            format!(
                "Failed to create beat output directory {}: {e}",
                self.beats_dir.display()
            )
        })?;

        let (midi_path, staged_payload, default_pattern, default_pattern_name) = match norm_stem {
            "drums" => {
                let title = format!("Drums ({norm_genre})");
                let m_path = self.beats_dir.join(format!("drums_{tag}.mid"));
                write_midi_file(&m_path, &[(&title, &drum_notes)], eff_bpm, DEFAULT_PPQ)?;
                let payload = FlPianoRollPayload {
                    track_name: title.clone(),
                    genre: norm_genre.to_string(),
                    bpm: eff_bpm,
                    root: norm_root.to_string(),
                    scale: norm_scale.to_string(),
                    ppq: DEFAULT_PPQ as u32,
                    clear_existing: req.clear_existing,
                    seed,
                    notes: drum_notes.iter().map(MidiNote::to_fl_note).collect(),
                };
                atomic_write_json(&self.beats_dir.join(format!("drums_{tag}.json")), &payload)?;
                (m_path, payload, 1u32, title)
            }
            "chords" => {
                let title = format!("Chords ({norm_root} {norm_scale})");
                let m_path = self.beats_dir.join(format!("chords_{tag}.mid"));
                write_midi_file(&m_path, &[(&title, &chord_notes)], eff_bpm, DEFAULT_PPQ)?;
                let payload = FlPianoRollPayload {
                    track_name: title.clone(),
                    genre: norm_genre.to_string(),
                    bpm: eff_bpm,
                    root: norm_root.to_string(),
                    scale: norm_scale.to_string(),
                    ppq: DEFAULT_PPQ as u32,
                    clear_existing: req.clear_existing,
                    seed,
                    notes: chord_notes.iter().map(MidiNote::to_fl_note).collect(),
                };
                atomic_write_json(&self.beats_dir.join(format!("chords_{tag}.json")), &payload)?;
                (m_path, payload, 2u32, title)
            }
            "melody" => {
                let title = format!("Melody ({norm_root} {norm_scale})");
                let m_path = self.beats_dir.join(format!("melody_{tag}.mid"));
                write_midi_file(&m_path, &[(&title, &melody_notes)], eff_bpm, DEFAULT_PPQ)?;
                let payload = FlPianoRollPayload {
                    track_name: title.clone(),
                    genre: norm_genre.to_string(),
                    bpm: eff_bpm,
                    root: norm_root.to_string(),
                    scale: norm_scale.to_string(),
                    ppq: DEFAULT_PPQ as u32,
                    clear_existing: req.clear_existing,
                    seed,
                    notes: melody_notes.iter().map(MidiNote::to_fl_note).collect(),
                };
                atomic_write_json(&self.beats_dir.join(format!("melody_{tag}.json")), &payload)?;
                (m_path, payload, 3u32, title)
            }
            "bass_808" => {
                let title = format!("808 Bass ({norm_root} {norm_scale})");
                let m_path = self.beats_dir.join(format!("bass_808_{tag}.mid"));
                write_midi_file(&m_path, &[(&title, &bass_notes)], eff_bpm, DEFAULT_PPQ)?;
                let payload = FlPianoRollPayload {
                    track_name: title.clone(),
                    genre: norm_genre.to_string(),
                    bpm: eff_bpm,
                    root: norm_root.to_string(),
                    scale: norm_scale.to_string(),
                    ppq: DEFAULT_PPQ as u32,
                    clear_existing: req.clear_existing,
                    seed,
                    notes: bass_notes.iter().map(MidiNote::to_fl_note).collect(),
                };
                atomic_write_json(
                    &self.beats_dir.join(format!("bass_808_{tag}.json")),
                    &payload,
                )?;
                (m_path, payload, 4u32, title)
            }
            _ => {
                // full_bundle: write clean project folder containing all 4 stems (.mid + .json),
                // a combined multi-track SMF Type 1 `.mid`, a `bundle_manifest.json`, and
                // stage the color-coded score JSON at `%TEMP%\aether_pianoroll_score.json`.
                let project_dir = self.beats_dir.join(&tag);
                fs::create_dir_all(&project_dir).map_err(|e| {
                    format!(
                        "Failed to create bundle folder {}: {e}",
                        project_dir.display()
                    )
                })?;

                let drums_title = format!("Drums ({norm_genre})");
                let chords_title = format!("Chords ({norm_root} {norm_scale})");
                let melody_title = format!("Melody ({norm_root} {norm_scale})");
                let bass_title = format!("808 Bass ({norm_root} {norm_scale})");

                let stem_defs: [(&str, &str, &[MidiNote]); 4] = [
                    ("drums", &drums_title, &drum_notes),
                    ("chords", &chords_title, &chord_notes),
                    ("melody", &melody_title, &melody_notes),
                    ("bass_808", &bass_title, &bass_notes),
                ];

                let mut stems_manifest = BTreeMap::new();
                for (stem_key, title, nlist) in stem_defs {
                    let s_mid = project_dir.join(format!("{stem_key}_{tag}.mid"));
                    let s_json = project_dir.join(format!("{stem_key}_{tag}.json"));
                    write_midi_file(&s_mid, &[(title, nlist)], eff_bpm, DEFAULT_PPQ)?;
                    let s_payload = FlPianoRollPayload {
                        track_name: title.to_string(),
                        genre: norm_genre.to_string(),
                        bpm: eff_bpm,
                        root: norm_root.to_string(),
                        scale: norm_scale.to_string(),
                        ppq: DEFAULT_PPQ as u32,
                        clear_existing: req.clear_existing,
                        seed,
                        notes: nlist.iter().map(MidiNote::to_fl_note).collect(),
                    };
                    atomic_write_json(&s_json, &s_payload)?;
                    stems_manifest.insert(
                        stem_key.to_string(),
                        StemManifestEntry {
                            track_name: title.to_string(),
                            note_count: nlist.len(),
                            midi_path: s_mid.to_string_lossy().into_owned(),
                            pianoroll_json_path: s_json.to_string_lossy().into_owned(),
                        },
                    );
                }

                // Multi-track SMF Type 1 combined MIDI file
                let combined_midi = project_dir.join(format!("full_beat_{tag}.mid"));
                write_midi_file(
                    &combined_midi,
                    &[
                        (&drums_title, &drum_notes),
                        (&chords_title, &chord_notes),
                        (&melody_title, &melody_notes),
                        (&bass_title, &bass_notes),
                    ],
                    eff_bpm,
                    DEFAULT_PPQ,
                )?;

                // Color-coded combined Piano Roll payload (chords=1, melody=2, 808=3, drums=0)
                let mut combined_notes: Vec<FlNote> = Vec::with_capacity(
                    drum_notes.len() + chord_notes.len() + melody_notes.len() + bass_notes.len(),
                );
                combined_notes.extend(drum_notes.iter().map(MidiNote::to_fl_note));
                combined_notes.extend(chord_notes.iter().map(MidiNote::to_fl_note));
                combined_notes.extend(melody_notes.iter().map(MidiNote::to_fl_note));
                combined_notes.extend(bass_notes.iter().map(MidiNote::to_fl_note));
                combined_notes.sort_by_key(|n| (n.time, n.number));

                let combined_title = format!("Full Beat ({norm_genre} {norm_root} {norm_scale})");
                let staged_payload = FlPianoRollPayload {
                    track_name: combined_title.clone(),
                    genre: norm_genre.to_string(),
                    bpm: eff_bpm,
                    root: norm_root.to_string(),
                    scale: norm_scale.to_string(),
                    ppq: DEFAULT_PPQ as u32,
                    clear_existing: req.clear_existing,
                    seed,
                    notes: combined_notes,
                };

                let mut pattern_map = BTreeMap::new();
                pattern_map.insert("drums".to_string(), 1);
                pattern_map.insert("chords".to_string(), 2);
                pattern_map.insert("melody".to_string(), 3);
                pattern_map.insert("bass_808".to_string(), 4);

                let mut mixer_map = BTreeMap::new();
                mixer_map.insert("kick".to_string(), 1);
                mixer_map.insert("snare_clap".to_string(), 2);
                mixer_map.insert("hihats".to_string(), 3);
                mixer_map.insert("bass_808".to_string(), 4);
                mixer_map.insert("chords".to_string(), 5);
                mixer_map.insert("melody".to_string(), 6);

                let manifest = BeatBundleManifest {
                    ok: true,
                    genre: norm_genre.to_string(),
                    root: norm_root.to_string(),
                    scale: norm_scale.to_string(),
                    bpm: eff_bpm,
                    bars: eff_bars,
                    seed,
                    progression_degrees: degrees,
                    kick_steps_per_bar: kick_steps,
                    output_dir: project_dir.to_string_lossy().into_owned(),
                    combined_midi_path: combined_midi.to_string_lossy().into_owned(),
                    staged_pianoroll_path: self
                        .pianoroll_score_path()
                        .to_string_lossy()
                        .into_owned(),
                    stems: stems_manifest,
                    pattern_map,
                    mixer_map,
                };
                atomic_write_json(&project_dir.join("bundle_manifest.json"), &manifest)?;

                (combined_midi, staged_payload, 1u32, combined_title)
            }
        };

        // Stage active Piano Roll score atomically at `%TEMP%\aether_pianoroll_score.json`
        let staged_path = self.stage_pianoroll_payload(&staged_payload)?;

        let eff_pattern = Some(req.pattern.unwrap_or(default_pattern).clamp(1, 999));
        let eff_pattern_name = req
            .pattern_name
            .clone()
            .filter(|s| !s.trim().is_empty())
            .or(Some(default_pattern_name));

        let mut rpc_cmds = Vec::new();
        if req.apply_rpc {
            rpc_cmds.push(("set_tempo".to_string(), json!({ "bpm": eff_bpm })));
            if let Some(pat) = eff_pattern {
                let mut p = json!({ "pattern": pat });
                if let Some(ref pname) = eff_pattern_name {
                    p["name"] = json!(pname);
                }
                rpc_cmds.push(("select_pattern".to_string(), p));
            }
        }

        let result = FlBeatResult {
            ok: true,
            genre: norm_genre.to_string(),
            root_key: norm_root.to_string(),
            scale: norm_scale.to_string(),
            bpm: eff_bpm,
            bars: eff_bars,
            stem: norm_stem.to_string(),
            note_count: staged_payload.notes.len(),
            pattern: eff_pattern,
            pattern_name: eff_pattern_name,
            midi_path: midi_path.to_string_lossy().into_owned(),
            pianoroll_json_path: staged_path.to_string_lossy().into_owned(),
            rpc_applied: false,
            error: None,
        };

        Ok((result, rpc_cmds))
    }

    fn record_beat_into_memory(res: &FlBeatResult, memory: &SessionMemory) {
        memory.record_fl_beat(res);
        if res.ok && res.stem == "full_bundle" {
            memory.update_fl_context(
                Some(res.bpm),
                Some(&res.root_key),
                Some(&res.scale),
                Some(&res.genre),
                Some((1, &format!("{} Drums", res.genre), "drums")),
            );
            memory.update_fl_context(
                None,
                None,
                None,
                None,
                Some((
                    2,
                    &format!("{} {} Chords", res.root_key, res.scale),
                    "chords",
                )),
            );
            memory.update_fl_context(
                None,
                None,
                None,
                None,
                Some((
                    3,
                    &format!("{} {} Melody", res.root_key, res.scale),
                    "melody",
                )),
            );
            memory.update_fl_context(
                None,
                None,
                None,
                None,
                Some((
                    4,
                    &format!("{} {} 808 Bass", res.root_key, res.scale),
                    "bass_808",
                )),
            );
        }
    }

    /// Synchronous pure-Rust beat generator (generates MIDI + stages Piano Roll JSON +
    /// dispatches optional `AetherBridge` RPC + updates `SessionMemory`).
    pub fn generate_beat_sync(
        &self,
        req: &FlBeatRequest,
        memory: &SessionMemory,
    ) -> Result<FlBeatResult, String> {
        let (mut result, rpc_cmds) = self.generate_beat_files(req)?;
        if !rpc_cmds.is_empty() {
            let mut all_ok = true;
            for (cmd, params) in rpc_cmds {
                if self
                    .send_command_sync(&cmd, params, None, None, None)
                    .is_err()
                {
                    all_ok = false;
                }
            }
            result.rpc_applied = all_ok;
        }
        Self::record_beat_into_memory(&result, memory);
        Ok(result)
    }

    /// Pure-Rust 0-token music-theory beat generator (`trap`, `drill`, `boombap`, `lofi`,
    /// `house`, `synthwave` across `minor`, `major`, `harmonic_minor`, `phrygian`, `dorian`):
    /// 1. Generates scale-locked `FlPianoRollPayload` (`ppq = 96`).
    /// 2. Atomically writes `%TEMP%\aether_pianoroll_score.json` for `aether_apply.pyscript`.
    /// 3. Writes Standard MIDI File (`.mid` SMF) to `%TEMP%\aether_beats\...`.
    /// 4. If `req.apply_rpc`: dispatches `set_tempo` + `select_pattern` via `send_command`.
    /// 5. Records musical context into `memory.record_fl_beat(&res)`.
    pub async fn generate_beat(
        &self,
        req: &FlBeatRequest,
        memory: &SessionMemory,
    ) -> Result<FlBeatResult, String> {
        let (mut result, rpc_cmds) = self.generate_beat_files(req)?;
        if !rpc_cmds.is_empty() {
            let mut all_ok = true;
            for (cmd, params) in rpc_cmds {
                if self
                    .send_command(&cmd, params, None, None, None)
                    .await
                    .is_err()
                {
                    all_ok = false;
                }
            }
            result.rpc_applied = all_ok;
        }
        Self::record_beat_into_memory(&result, memory);
        Ok(result)
    }
}

// ---------------------------------------------------------------------------
// High-Level MCP Dispatcher
// ---------------------------------------------------------------------------

/// High-level synchronous MCP dispatcher for `aether_fl_beat`.
///
/// Generates scale-locked MIDI + FL Studio Piano Roll JSON, dispatches optional
/// `device_AetherBridge.py` atomic RPC, and updates `SessionMemory` with active
/// BPM/key/scale/patterns. Always returns a structured `FlBeatResult` (with `ok = false`
/// and `error = Some(...)` on invalid input or IO failure).
pub fn handle_fl_beat(req: &FlBeatRequest, memory: &SessionMemory) -> FlBeatResult {
    let engine = FlStudioEngine::new();
    handle_fl_beat_with_engine(&engine, req, memory)
}

/// Variant of [`handle_fl_beat`] accepting a caller-supplied [`FlStudioEngine`].
pub fn handle_fl_beat_with_engine(
    engine: &FlStudioEngine,
    req: &FlBeatRequest,
    memory: &SessionMemory,
) -> FlBeatResult {
    match engine.generate_beat_sync(req, memory) {
        Ok(res) => res,
        Err(err) => FlBeatResult {
            ok: false,
            genre: req.genre.clone(),
            root_key: req.root_key.clone(),
            scale: req.scale.clone(),
            bpm: req.bpm.unwrap_or_else(|| genre_default_bpm(&req.genre)),
            bars: req.bars,
            stem: req.stem.clone(),
            note_count: 0,
            pattern: req.pattern,
            pattern_name: req.pattern_name.clone(),
            midi_path: String::new(),
            pianoroll_json_path: String::new(),
            rpc_applied: false,
            error: Some(err),
        },
    }
}

// ---------------------------------------------------------------------------
// Unit Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_test_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "aether_fl_test_{}_{}",
            tag,
            &Uuid::new_v4().simple().to_string()[..8]
        ));
        fs::create_dir_all(&dir).expect("create temp test dir");
        dir
    }

    /// Minimal independent SMF binary validator verifying header, chunk lengths,
    /// VLQ structure, Tempo meta-event, Note On/Off events, and End-of-Track markers.
    fn assert_valid_smf(bytes: &[u8], expected_format: u16, expected_tracks: u16) {
        assert!(bytes.len() >= 14, "SMF too short");
        assert_eq!(&bytes[0..4], b"MThd", "missing MThd magic");
        let hdr_len = u32::from_be_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
        assert_eq!(hdr_len, 6, "MThd length must be 6");
        let format = u16::from_be_bytes([bytes[8], bytes[9]]);
        let ntracks = u16::from_be_bytes([bytes[10], bytes[11]]);
        let ppq = u16::from_be_bytes([bytes[12], bytes[13]]);
        assert_eq!(format, expected_format, "unexpected SMF format");
        assert_eq!(ntracks, expected_tracks, "unexpected track count");
        assert_eq!(ppq, DEFAULT_PPQ, "unexpected PPQ");

        let mut offset = 14usize;
        let mut found_tempo = false;
        let mut total_note_ons = 0usize;
        let mut total_note_offs = 0usize;

        for track_idx in 0..ntracks {
            assert!(
                offset + 8 <= bytes.len(),
                "truncated MTrk header on track {track_idx}"
            );
            assert_eq!(&bytes[offset..offset + 4], b"MTrk", "missing MTrk magic");
            let trk_len = u32::from_be_bytes([
                bytes[offset + 4],
                bytes[offset + 5],
                bytes[offset + 6],
                bytes[offset + 7],
            ]) as usize;
            offset += 8;
            let trk_end = offset + trk_len;
            assert!(
                trk_end <= bytes.len(),
                "MTrk payload exceeds file bounds on track {track_idx}"
            );
            // Must end with End-Of-Track meta event (FF 2F 00)
            assert!(trk_len >= 4, "MTrk body too short");
            assert_eq!(
                &bytes[trk_end - 3..trk_end],
                &[0xFF, 0x2F, 0x00],
                "MTrk missing End-Of-Track meta-event"
            );

            // Walk every VLQ + event inside the track to ensure structural validity
            let mut cursor = offset;
            while cursor < trk_end {
                // Parse VLQ delta time
                let mut vlq_bytes = 0;
                loop {
                    assert!(cursor < trk_end, "unterminated VLQ");
                    let b = bytes[cursor];
                    cursor += 1;
                    vlq_bytes += 1;
                    assert!(vlq_bytes <= 4, "VLQ exceeded 4 bytes");
                    if (b & 0x80) == 0 {
                        break;
                    }
                }
                assert!(cursor < trk_end, "missing status byte after VLQ");
                let status = bytes[cursor];
                cursor += 1;

                if status == 0xFF {
                    // Meta event: type + VLQ len + data
                    let meta_type = bytes[cursor];
                    cursor += 1;
                    let mut mlen: usize = 0;
                    loop {
                        let b = bytes[cursor];
                        cursor += 1;
                        mlen = (mlen << 7) | ((b & 0x7F) as usize);
                        if (b & 0x80) == 0 {
                            break;
                        }
                    }
                    if meta_type == 0x51 && mlen == 3 {
                        found_tempo = true;
                    }
                    cursor += mlen;
                } else {
                    let kind = status & 0xF0;
                    match kind {
                        0x90 => {
                            let pitch = bytes[cursor];
                            let vel = bytes[cursor + 1];
                            assert!(pitch <= 127);
                            assert!(vel <= 127);
                            total_note_ons += 1;
                            cursor += 2;
                        }
                        0x80 => {
                            let pitch = bytes[cursor];
                            let vel = bytes[cursor + 1];
                            assert!(pitch <= 127);
                            assert!(vel <= 127);
                            total_note_offs += 1;
                            cursor += 2;
                        }
                        _ => panic!("unexpected MIDI status byte 0x{status:02X}"),
                    }
                }
            }
            assert_eq!(cursor, trk_end, "MTrk parse did not land cleanly on chunk end");
            offset = trk_end;
        }

        assert_eq!(offset, bytes.len(), "trailing unparsed bytes after last MTrk");
        assert!(found_tempo, "missing Tempo meta event (FF 51 03)");
        assert!(total_note_ons > 0, "SMF should contain Note On events");
        assert_eq!(
            total_note_ons, total_note_offs,
            "every Note On must have a matching Note Off"
        );
    }

    #[test]
    fn vlq_encoding_matches_standard_midi_spec() {
        assert_eq!(encode_vlq(0), vec![0x00]);
        assert_eq!(encode_vlq(0x40), vec![0x40]);
        assert_eq!(encode_vlq(0x7F), vec![0x7F]);
        assert_eq!(encode_vlq(0x80), vec![0x81, 0x00]);
        assert_eq!(encode_vlq(0x2000), vec![0xC0, 0x00]);
        assert_eq!(encode_vlq(0x3FFF), vec![0xFF, 0x7F]);
        assert_eq!(encode_vlq(0x4000), vec![0x81, 0x80, 0x00]);
        assert_eq!(encode_vlq(0x001F_FFFF), vec![0xFF, 0xFF, 0x7F]);
    }

    #[test]
    fn all_6_genres_and_5_scales_produce_valid_smf_and_scale_locked_pitches() {
        let tmp = temp_test_dir("matrix");
        let engine = FlStudioEngine::with_rpc_dir(tmp.clone());
        let memory = SessionMemory::new();

        let roots = ["C", "C#", "Db", "F#", "Bb", "G"];

        for (g_idx, &genre) in SUPPORTED_GENRES.iter().enumerate() {
            for (s_idx, &scale) in SUPPORTED_SCALES.iter().enumerate() {
                let root = roots[(g_idx + s_idx) % roots.len()];
                let (norm_root, root_pc) = normalize_root(root).unwrap();
                let (_, intervals) = normalize_scale(scale).unwrap();
                let allowed = scale_pitch_classes(root_pc, intervals);

                // Verify full_bundle writes valid Type 1 4-track SMF + 4 individual stem SMFs
                let req = FlBeatRequest {
                    genre: genre.to_string(),
                    root_key: root.to_string(),
                    scale: scale.to_string(),
                    bpm: None,
                    bars: 4,
                    stem: "full_bundle".to_string(),
                    pattern: Some(1),
                    pattern_name: None,
                    seed: Some(42 + (g_idx * 10 + s_idx) as u64),
                    clear_existing: true,
                    apply_rpc: false,
                };
                let res = handle_fl_beat_with_engine(&engine, &req, &memory);
                assert!(
                    res.ok,
                    "failed for {genre}/{scale}/{root}: {:?}",
                    res.error
                );
                assert_eq!(res.genre, genre);
                assert_eq!(res.scale, scale);
                assert_eq!(res.root_key, norm_root);
                assert!(res.note_count >= 50);

                // Verify combined SMF Type 1 (4 tracks)
                let combined_bytes =
                    fs::read(&res.midi_path).expect("read combined .mid");
                assert_valid_smf(&combined_bytes, 1, 4);

                // Verify bundle manifest & all 4 individual stem .mid + .json files
                let bundle_dir = Path::new(&res.midi_path).parent().unwrap();
                let manifest_raw = fs::read_to_string(bundle_dir.join("bundle_manifest.json"))
                    .expect("read bundle_manifest.json");
                let manifest: BeatBundleManifest =
                    serde_json::from_str(&manifest_raw).expect("parse bundle manifest");
                assert_eq!(manifest.stems.len(), 4);

                for stem_key in ["drums", "chords", "melody", "bass_808"] {
                    let entry = manifest.stems.get(stem_key).expect("stem present");
                    let stem_mid = fs::read(&entry.midi_path).expect("read stem .mid");
                    assert_valid_smf(&stem_mid, 0, 1);

                    let stem_json_raw = fs::read_to_string(&entry.pianoroll_json_path)
                        .expect("read stem .json");
                    let payload: FlPianoRollPayload =
                        serde_json::from_str(&stem_json_raw).expect("parse stem payload");
                    assert_eq!(payload.ppq, DEFAULT_PPQ as u32);
                    assert!(!payload.notes.is_empty());

                    // Pitched stems MUST be 100% locked to the requested scale!
                    if stem_key != "drums" {
                        for n in &payload.notes {
                            assert!(
                                allowed[(n.number % 12) as usize],
                                "out-of-scale note {} in {genre}/{scale}/{norm_root} stem={stem_key}",
                                n.number
                            );
                            assert!((0.02..=1.0).contains(&n.velocity));
                            assert!((0.0..=1.0).contains(&n.pan));
                            assert!(n.length >= 1);
                        }
                    }

                    // Drill 808 bass MUST include FL Studio slide note markers!
                    if genre == "drill" && stem_key == "bass_808" {
                        assert!(
                            payload.notes.iter().any(|n| n.slide),
                            "drill 808 bass must emit FL Studio slide notes"
                        );
                    }
                }
            }
        }

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn pianoroll_json_matches_aether_apply_pyscript_schema_and_updates_memory() {
        let tmp = temp_test_dir("schema");
        let engine = FlStudioEngine::with_rpc_dir(tmp.clone());
        let memory = SessionMemory::new();

        let req = FlBeatRequest {
            genre: "drill".to_string(),
            root_key: "F#".to_string(),
            scale: "harmonic_minor".to_string(),
            bpm: Some(144.0),
            bars: 4,
            stem: "bass_808".to_string(),
            pattern: Some(4),
            pattern_name: Some("UK Drill 808s".to_string()),
            seed: Some(99),
            clear_existing: true,
            apply_rpc: true,
        };

        let res = handle_fl_beat_with_engine(&engine, &req, &memory);
        assert!(res.ok, "unexpected error: {:?}", res.error);
        assert!(res.rpc_applied);
        assert_eq!(res.bpm, 144.0);
        assert_eq!(res.pattern, Some(4));

        // Verify staged `%TEMP%\aether_pianoroll_score.json` schema matches `aether_apply.pyscript`
        let raw = fs::read_to_string(&res.pianoroll_json_path).expect("read staged json");
        let v: Value = serde_json::from_str(&raw).expect("valid json");
        assert_eq!(v["genre"], "drill");
        assert_eq!(v["root"], "F#");
        assert_eq!(v["scale"], "harmonic_minor");
        assert_eq!(v["bpm"], 144.0);
        assert_eq!(v["ppq"], 96);
        assert_eq!(v["clear_existing"], true);
        assert_eq!(v["seed"], 99);
        let notes = v["notes"].as_array().expect("notes array");
        assert!(!notes.is_empty());
        assert!(notes.iter().any(|n| n.get("slide") == Some(&Value::Bool(true))));
        for n in notes {
            assert!(n.get("number").and_then(Value::as_u64).unwrap() <= 127);
            assert!(n.get("time").and_then(Value::as_u64).is_some());
            assert!(n.get("length").and_then(Value::as_u64).unwrap() >= 1);
            let vel = n.get("velocity").and_then(Value::as_f64).unwrap();
            assert!((0.02..=1.0).contains(&vel));
            let pan = n.get("pan").and_then(Value::as_f64).unwrap();
            assert!((0.0..=1.0).contains(&pan));
            assert!(n.get("color").and_then(Value::as_u64).unwrap() <= 15);
        }

        // Verify SessionMemory was updated with active BPM, key, scale, and pattern
        let snap = memory.snapshot();
        let fl_ctx = snap.fl_context.expect("fl_context must be populated");
        assert_eq!(fl_ctx.bpm, 144.0);
        assert_eq!(fl_ctx.key, "F#");
        assert_eq!(fl_ctx.scale, "harmonic_minor");
        assert_eq!(fl_ctx.genre.as_deref(), Some("drill"));
        assert!(fl_ctx
            .patterns
            .iter()
            .any(|p| p.pattern == 4 && p.name == "UK Drill 808s"));

        let _ = fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn atomic_dropbox_rpc_and_heartbeat_match_device_aether_bridge() {
        let tmp = temp_test_dir("rpc");
        let engine = FlStudioEngine::with_rpc_dir(tmp.clone());

        // Write a fresh simulated `device_AetherBridge.py` heartbeat
        atomic_write_json(
            &engine.heartbeat_path(),
            &json!({
                "bridge": "AetherBridge",
                "in_fl_studio": true,
                "timestamp": unix_now_secs(),
                "status": {
                    "in_fl_studio": true,
                    "is_playing": true,
                    "is_recording": false,
                    "bpm": 142.0,
                    "loop_mode": "pattern",
                    "pattern_number": 2,
                    "pattern_name": "Dark Chords",
                    "channel_count": 6,
                    "selected_channel": 1,
                    "mixer_track": 5,
                    "fl_version": "24.1.0"
                }
            }),
        )
        .unwrap();

        assert!(engine.is_bridge_connected());
        let status = engine.get_status();
        assert!(status.bridge_active);
        assert!(status.in_fl_studio);
        assert!(status.is_playing);
        assert_eq!(status.bpm, Some(142.0));
        assert_eq!(status.pattern_number, Some(2));
        assert_eq!(status.pattern_name.as_deref(), Some("Dark Chords"));
        assert_eq!(status.fl_version.as_deref(), Some("24.1.0"));

        // Verify all required RPC commands write exact atomic JSON schemas
        let rpc_cases: [(&str, Value); 8] = [
            ("set_tempo", json!({"bpm": 146.0})),
            ("play", json!({})),
            ("stop", json!({})),
            ("select_pattern", json!({"pattern": 3, "name": "Lead"})),
            ("set_mixer_volume", json!({"track": 4, "volume": 0.78})),
            ("mute_track", json!({"track": 2, "muted": true})),
            ("route_channel", json!({"channel": 1, "mixer_track": 5})),
            ("focus_window", json!({"window": "pianoroll"})),
        ];

        for (cmd, params) in rpc_cases {
            // Remove heartbeat temporarily for instant queued test
            let _ = fs::remove_file(engine.heartbeat_path());
            let resp = engine
                .send_command(cmd, params, None, None, None)
                .await
                .expect("send_command ok");
            assert_eq!(resp["ok"], true);
            assert_eq!(resp["command"], cmd);

            // Inspect written `aether_fl_rpc.json` matches `device_AetherBridge.py` contract
            let req_raw =
                fs::read_to_string(engine.request_path()).expect("read aether_fl_rpc.json");
            let req_json: Value = serde_json::from_str(&req_raw).expect("valid rpc json");
            assert_eq!(req_json["command"], cmd);
            assert!(req_json["request_id"].as_str().unwrap().len() == 12);
            assert!(req_json["params"].is_object());
            assert!(req_json["timestamp"].as_f64().is_some());

            // Ensure zero leftover `.tmp` files after atomic rename
            let leftover_tmps: Vec<_> = fs::read_dir(&tmp)
                .unwrap()
                .filter_map(Result::ok)
                .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
                .collect();
            assert!(leftover_tmps.is_empty(), "found leftover temp files");
        }

        // Test `stage_pianoroll_score` RPC action directly
        let stage_res = engine
            .send_command(
                "stage_pianoroll_score",
                json!({
                    "payload": {
                        "track_name": "Test Lead",
                        "genre": "trap",
                        "bpm": 140.0,
                        "root": "C",
                        "scale": "minor",
                        "ppq": 96,
                        "clear_existing": true,
                        "seed": 7,
                        "notes": [
                            {"number": 60, "time": 0, "length": 48, "velocity": 0.85, "pan": 0.5, "color": 2}
                        ]
                    }
                }),
                None,
                None,
                None,
            )
            .await
            .expect("stage_pianoroll_score ok");
        assert_eq!(stage_res["ok"], true);
        assert_eq!(stage_res["note_count"], 1);
        assert!(engine.pianoroll_score_path().is_file());

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn embedded_script_installer_writes_exact_scripts_to_temp_dir() {
        let tmp = temp_test_dir("install");
        let res = install_fl_scripts(Some(&tmp)).expect("install_fl_scripts ok");

        assert!(res.bridge_script_path.is_file());
        assert!(res.pianoroll_script_path.is_file());
        assert!(res
            .bridge_script_path
            .ends_with(Path::new("Hardware/AetherBridge/device_AetherBridge.py")));
        assert!(res
            .pianoroll_script_path
            .ends_with(Path::new("Piano roll scripts/Aether/aether_apply.pyscript")));

        let installed_bridge = fs::read_to_string(&res.bridge_script_path).unwrap();
        let installed_apply = fs::read_to_string(&res.pianoroll_script_path).unwrap();
        assert_eq!(installed_bridge, EMBEDDED_AETHER_BRIDGE_PY);
        assert_eq!(installed_apply, EMBEDDED_AETHER_APPLY_PYSCRIPT);
        assert!(installed_bridge.contains("# name=AetherBridge"));
        assert!(installed_apply.contains("def apply(form):"));

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn invalid_inputs_return_graceful_error_result() {
        let tmp = temp_test_dir("invalid");
        let engine = FlStudioEngine::with_rpc_dir(tmp.clone());
        let memory = SessionMemory::new();

        let bad_req = FlBeatRequest {
            genre: "polka_dubstep".to_string(),
            root_key: "C".to_string(),
            scale: "minor".to_string(),
            bpm: None,
            bars: 4,
            stem: "drums".to_string(),
            pattern: None,
            pattern_name: None,
            seed: None,
            clear_existing: true,
            apply_rpc: false,
        };
        let res = handle_fl_beat_with_engine(&engine, &bad_req, &memory);
        assert!(!res.ok);
        assert!(res.error.as_deref().unwrap_or("").contains("Unsupported genre"));

        let _ = fs::remove_dir_all(&tmp);
    }
}
