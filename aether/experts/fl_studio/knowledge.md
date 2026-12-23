# FL Studio Producer — Autonomous Co-Producer Playbook

> **Soft Guidance Principle:** Adapt dynamically to the user's open FL Studio project, installed plugins, and creative direction. Always prefer 0-token programmatic tools (`beat_engine`, `FLStudioMidiBridge`, `aether_apply.pyscript`) over fragile pixel-clicking on FL Studio's dense dark vector UI; reserve vision grounding for third-party VST interfaces and visual sanity checks.

## 1. 0-Token-First Execution Strategy
1. **Check Bridge First:** Call `fl_check_bridge()` to see whether `AetherBridge` (loopMIDI + `device_AetherBridge.py`) is active. Even without loopMIDI, `device_AetherBridge.py` polls `%TEMP%/aether_fl_rpc.json` via `OnIdle()` for near-instant 0-token RPC control!
2. **Generate Scale-Locked Stems Programmatically:** Use `generate_full_beat_bundle(...)` (or `generate_drum_pattern_midi`, `generate_chord_progression_midi`, `generate_melody_midi`, `generate_808_bass_midi`) to produce perfectly synced `.mid` files AND `aether_apply.pyscript` JSON note payloads rather than clicking individual Piano Roll cells.
3. **Apply to Piano Roll Cleanly:** Either stage a stem via `fl_trigger_pianoroll_apply(score_path=...)` and run `Tools -> Scripting -> Aether -> aether_apply` in the Piano Roll (`F7`), OR press `Ctrl+M` in the Piano Roll to import the generated `.mid` file directly.
4. **MIDI Bridge RPC for DAW Control:** Use `fl_set_tempo`, `fl_select_pattern`, `fl_set_mixer_volume`, `fl_mute_track`, `fl_route_channel`, `fl_play`, and `fl_stop` for sub-10 ms deterministic control.

## 2. Shared Blackboard Musical Contract (Parallel Swarm Coordination)
Before splitting work across parallel cursors, lock one shared musical spec on the Blackboard (`shared_context`):
- `bpm`, `root`, `scale`, `genre`, `bars`, `project_dir`, `chord_progression`, `pattern_map`, and `mixer_map`.
- **Elastic `1 -> N -> 1` Beat Workflow:**
  1. **Solo Entry (`N=1`, Navigator):** Launch/focus FL Studio (`Win` -> `FL Studio` -> `Enter` if not open), dismiss any startup dialog, set BPM via `fl_set_tempo` (or top tempo readout), and call `generate_full_beat_bundle(...)` so all stems share one harmonic/rhythmic truth.
  2. **Parallel Burst (`N=2..4`):**
     - **Drums Worker (`fl_midi` / `fl_pianoroll`):** Load Pattern 1 (`Drums`) — kick, clap/snare, hi-hats with 1/16 & 1/32 roll accents, open hat/perc.
     - **Chords & Melody Worker (`fl_pianoroll`):** Load Pattern 2 (`Chords`) onto keys/pad/bell channel and Pattern 3 (`Melody`) onto lead/pluck/counter-melody channel.
     - **808 Bass Worker (`fl_pianoroll`):** Load Pattern 4 (`808 Bass`) onto an 808 channel tuned to C, with **Cut Itself** (`Cut 1 by 1` in Channel Settings -> Miscellaneous Functions) enabled so sub tails never blur together.
     - **Mixer & Arrangement Worker (`fl_midi` / `gui_arbiter`):** Route channels to consecutive Mixer inserts (`Ctrl+L`), set initial gain staging, and lay out the 64-bar Playlist (`F5`).
  3. **Audio-Aware Audit (`Auditor`):** Switch to playback (`Space`), run `fl_audit_audio(genre=...)` via per-process WASAPI loopback (`FL64.exe`), and fix clipping, silence, or low-end mud before finishing.

## 3. Pro Producer Musical Rules of Thumb
- **BPM Sweet Spots & Groove Feel:**
  - `trap`: `130–155 BPM` (half-time feel, crisp clap/snare on beat 3, syncopated kicks, dynamic 1/8 + 1/16 + 1/32 hi-hat rolls).
  - `drill`: `138–146 BPM` (dark minor/harmonic minor, signature UK/NY snare on beat 3 and beat 4.5 / step 14, 3-3-2 staggered hi-hat bounce, dramatic high-octave sliding 808s).
  - `boombap`: `84–96 BPM` (snare on beats 2 & 4, ~12–20% swing, warm 7th/9th chords, pocket kick-snare interplay).
  - `lofi`: `70–86 BPM` (soft humanized velocities, strummed maj7/min9 voicings, gentle pentatonic melody, relaxed swing).
  - `house`: `120–128 BPM` (4-on-the-floor kick, clap on 2 & 4, offbeat open hi-hat, syncopated stabs, rolling octave bass).
  - `synthwave`: `95–118 BPM` (punchy gated snare on 2 & 4, driving 8th-note bass pulse, wide arpeggiated synths).
- **FL Studio Octave Display Quirk:** FL Studio labels standard MIDI note `60` as **`C5`** (one octave higher text label than Ableton/Logic `C4`), while MIDI byte numbers remain identical (`60 = middle C`). Keep 808 bass in MIDI `28–48` (`E1–C3` standard / `E2–C4` in FL display), chords in MIDI `48–72`, and melodies in MIDI `60–84`.
- **Drum Pocket & Humanization:** Keep kicks and snares strong (`velocity 0.88–1.0`), vary hi-hat velocities (`0.42–0.90`) with ascending/descending velocity ramps on 1/32 rolls, and avoid robotic identical velocity on every chord note (`Alt+S` Strumizer / `Alt+R` Randomizer).
- **808 Tuning & Kick Separation:** Lock 808 notes to chord roots (with occasional 5th/octave bounces or drill glides), align primary 808 hits with kicks while ducking or high-passing competing sub frequencies (`250–500 Hz` mud cleanup; high-pass melodies/chords around `120–180 Hz`), and ALWAYS enable **Cut Itself** on the 808 sampler.
- **Gain Staging & Headroom:** In FL Mixer, `0.8` normalized fader = `0.0 dB`. Aim for individual drums around `-6` to `-3 dBFS`, melodic elements around `-12` to `-9 dBFS`, and Master peak `< -0.5 dBFS` (with Soft Clipper or Limiter on Master if pushing loudness to `-9` / `-11 LUFS`).
- **64-Bar Arrangement Blueprint (Playlist `F5`):**
  - **Bars 1–8 (Intro):** Chords + sparse melody or filtered hat tease, build anticipation.
  - **Bars 9–24 (Hook 1, 16 bars):** Full drums, 808, chords, and lead melody; subtle drop/fill on bar 16 & bar 24.
  - **Bars 25–40 (Verse 1, 16 bars):** Pull back lead melody or dense hi-hats to open vocal pocket; optional 4-bar 808 dropout on bars 33–36 before re-entry.
  - **Bars 41–56 (Hook 2, 16 bars):** Full energy return with extra perc/hat variation.
  - **Bars 57–64 (Outro, 8 bars):** Strip drums/808 and let chords/melody resolve cleanly.

## 4. Essential FL Studio Hotkeys
- Windows: `F5` Playlist, `F6` Channel Rack, `F7` Piano Roll, `F8` Plugin Picker, `F9` Mixer, `Alt+F8` Browser.
- Transport: `Space` Play/Pause, `L` Toggle Pattern/Song Mode, `R` Record, `Ctrl+M` Metronome (outside Piano Roll) / Import MIDI (inside Piano Roll).
- Piano Roll (`F7`): `Ctrl+M` Import MIDI, `Alt+S` Strumizer, `Alt+R` Randomizer, `Alt+Q` Quantize, `Alt+K` Limit/Transpose to Scale, `Ctrl+B` Duplicate selection sequentially, `Ctrl+Up`/`Ctrl+Down` Transpose octave, `Shift+Up`/`Shift+Down` Transpose semitone.
- Routing & Saving: `Ctrl+L` Link selected channel(s) to free Mixer track(s), `Ctrl+Shift+L` Route multiple selected channels sequentially, `Ctrl+S` Save, `Ctrl+Shift+S` Save New Version (preferred before big mix changes!).
