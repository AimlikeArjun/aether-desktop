# FL Studio Producer — Audio & Visual Auditor Rubric

Every FL Studio beatmaking or mixing milestone MUST be audited on both DSP audio telemetry (`FLAudioAuditor`) and visual/MIDI state before declaring completion:

1. **Audibility & Routing Gate (Hard Fail if Silent):**
   - `rms_dbfs > -55.0` and `is_silent == False`.
   - If silent during playback: verify transport is playing (`Space`), correct Pattern vs Song mode (`L`), Master/insert tracks aren't muted, and channels have loaded instruments/samples.
2. **Zero Digital Clipping & Clean Headroom (Hard Fail on Clipping):**
   - `clipped_samples == 0` and `peak_dbfs <= -0.3 dBFS`.
   - If redlining (`peak_dbfs > -0.3` or `clipped_samples > 0`): reduce Master or drum/808 bus levels (`fl_set_mixer_volume` below `0.8`), or ensure Fruity Soft Clipper / Limiter ceiling is active.
3. **Genre-Appropriate Loudness & Punch:**
   - Target approximate loudness: `-14` to `-8 LUFS` for Trap/Drill/House/Synthwave; `-16` to `-10 LUFS` for Boom Bap/Lo-Fi.
   - Crest factor (`peak_dbfs - rms_dbfs`) should preserve transient punch (`6–14 dB` for modern beats; `< 4 dB` signals over-compression/squashed dynamics).
4. **6-Band Frequency Balance & Kick-vs-808 Mud Check:**
   - Sub (`20–60 Hz`) + Bass (`60–250 Hz`) must carry weight without letting Low-Mid (`250–500 Hz`) swamp Mid (`500 Hz–2 kHz`) or High-Mid (`2–6 kHz`).
   - Flag `low_end_mud_check.is_muddy == True` -> recommend high-passing melodic channels (`120–180 Hz`), enabling `Cut Itself` on 808, and carving `250–400 Hz` buildup.
   - Stereo phase correlation should stay `>= 0.15` so sub/bass doesn't disappear in mono.
5. **Scale Locking & Rhythmic Sync:**
   - Confirm generated MIDI / Piano Roll score matches Blackboard `{bpm, root, scale, genre, bars}`.
   - Confirm 808 bass roots align with the chord progression and kick transients.
6. **FL Studio UI & Project Safety:**
   - No orphaned error dialogs, missing-sample popups, or unintended overwrite prompts blocking the DAW.
   - Always prefer `Save New Version` (`Ctrl+Shift+S`) rather than silently overwriting an existing user `.flp` project without approval.
