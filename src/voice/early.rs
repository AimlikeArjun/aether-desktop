//! Speculative `EarlyTranscriber` and STT artifact scrubber for Aether v4.0.
//!
//! Adapted from `walidboulanouar/freefall` (`src/freefall/audio/early.py` & `utterance.py`,
//! MIT License, Copyright (c) 2026 Freefall contributors).
//!
//! Triggers a speculative draft transcription after `250ms` of trailing quiet while PTT is still
//! held; invalidates the draft immediately if trailing speech resumes above
//! `max(noise_db + after_margin_db, after_min_db)`.

use crate::voice::mic::FRAME_MS;

/// Default minimum peak frame energy required to consider an utterance worth transcribing.
pub const DEFAULT_HEARD_SPEECH_MIN_DB: f32 = -55.0;

/// Configuration parameters for [`EarlyTranscriber`].
#[derive(Debug, Clone, PartialEq)]
pub struct EarlyTranscriberConfig {
    /// Trailing quiet duration (ms) before triggering speculative draft STT (`250ms`).
    pub pause_ms: u32,
    /// Audio frame step duration in ms (`30ms`).
    pub frame_ms: u32,
    /// Strict continuation margin above `noise_db` that invalidates a draft (`6.0 dB`).
    pub after_margin_db: f32,
    /// Strict continuation minimum absolute threshold (`-52.0 dBFS`).
    pub after_min_db: f32,
}

impl Default for EarlyTranscriberConfig {
    fn default() -> Self {
        Self {
            pause_ms: 250,
            frame_ms: FRAME_MS,
            after_margin_db: 6.0,
            after_min_db: -52.0,
        }
    }
}

/// Decision returned by [`EarlyTranscriber::observe_frame`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EarlyDecision {
    /// Continue collecting frames; quiet pause not yet reached.
    Wait,
    /// Trailing quiet hit `pause_ms` with no draft yet — launch speculative STT now.
    TriggerDraft,
    /// Speech resumed after a draft was started — previously cached draft was invalidated.
    Invalidated,
    /// A valid draft is already cached and trailing frames remain quiet.
    Ready,
}

/// Speculative transcription draft tied to the audio length when it was computed.
#[derive(Debug, Clone, PartialEq)]
pub struct EarlyDraft {
    pub text: String,
    pub audio_len: usize,
    pub noise_db_at_start: f32,
}

/// Speculative pre-release transcription state machine.
#[derive(Debug, Clone)]
pub struct EarlyTranscriber {
    cfg: EarlyTranscriberConfig,
    quiet_ms: u32,
    triggered_for_audio_len: Option<usize>,
    draft: Option<EarlyDraft>,
    had_speech: bool,
}

impl Default for EarlyTranscriber {
    fn default() -> Self {
        Self::with_defaults()
    }
}

impl EarlyTranscriber {
    pub fn new(cfg: EarlyTranscriberConfig) -> Self {
        Self {
            cfg,
            quiet_ms: 0,
            triggered_for_audio_len: None,
            draft: None,
            had_speech: false,
        }
    }

    pub fn with_defaults() -> Self {
        Self::new(EarlyTranscriberConfig::default())
    }

    /// Reset all state between PTT utterances.
    pub fn reset(&mut self) {
        self.quiet_ms = 0;
        self.triggered_for_audio_len = None;
        self.draft = None;
        self.had_speech = false;
    }

    /// Strict continuation threshold used after a speculative draft pause begins.
    #[inline]
    pub fn continuation_threshold_db(&self, noise_db: f32) -> f32 {
        (noise_db + self.cfg.after_margin_db).max(self.cfg.after_min_db)
    }

    #[inline]
    pub fn has_valid_draft(&self) -> bool {
        self.draft.is_some()
    }

    #[inline]
    pub fn draft_text(&self) -> Option<&str> {
        self.draft.as_ref().map(|d| d.text.as_str())
    }

    #[inline]
    pub fn quiet_ms(&self) -> u32 {
        self.quiet_ms
    }

    /// Explicitly invalidate any speculative draft (e.g., if speech resumed or audio grew).
    pub fn invalidate(&mut self) {
        self.draft = None;
        self.triggered_for_audio_len = None;
        self.quiet_ms = 0;
    }

    /// Feed one `30ms` frame's energy (`db`), current adaptive `noise_db`, and total captured samples.
    pub fn observe_frame(&mut self, db: f32, noise_db: f32, total_samples: usize) -> EarlyDecision {
        let frame_ms = self.cfg.frame_ms.max(1);
        let cont_threshold = self.continuation_threshold_db(noise_db);
        let active = db >= cont_threshold;

        if active {
            self.had_speech = true;
            if self.draft.is_some() || self.triggered_for_audio_len.is_some() {
                self.invalidate();
                return EarlyDecision::Invalidated;
            }
            self.quiet_ms = 0;
            return EarlyDecision::Wait;
        }

        if !self.had_speech || total_samples == 0 {
            return EarlyDecision::Wait;
        }

        self.quiet_ms = self.quiet_ms.saturating_add(frame_ms);
        if self.draft.is_some() {
            return EarlyDecision::Ready;
        }
        if self.quiet_ms >= self.cfg.pause_ms && self.triggered_for_audio_len.is_none() {
            self.triggered_for_audio_len = Some(total_samples);
            return EarlyDecision::TriggerDraft;
        }

        EarlyDecision::Wait
    }

    /// Save the scrubbed result of a speculative draft STT run.
    ///
    /// Returns `Some(clean_text)` if accepted, or `None` if empty after scrubbing or invalidated.
    pub fn store_draft(
        &mut self,
        raw_text: &str,
        audio_len: usize,
        noise_db_at_start: f32,
    ) -> Option<String> {
        // Ignore stale draft if it was invalidated while STT ran.
        if self.triggered_for_audio_len != Some(audio_len) {
            return None;
        }
        let cleaned = scrub_transcript(raw_text);
        if cleaned.is_empty() {
            self.draft = None;
            return None;
        }
        self.draft = Some(EarlyDraft {
            text: cleaned.clone(),
            audio_len,
            noise_db_at_start,
        });
        Some(cleaned)
    }

    /// Consume and return the validated speculative draft upon PTT release.
    pub fn take_valid_draft(&mut self) -> Option<String> {
        let draft = self.draft.take()?;
        self.triggered_for_audio_len = None;
        self.quiet_ms = 0;
        Some(draft.text)
    }
}

/// Return `true` if at least one audio frame exceeded `min_db` (default `-55.0 dBFS`).
pub fn heard_speech(frames_db: &[f32], min_db: f32) -> bool {
    frames_db.iter().any(|&db| db >= min_db)
}

/// Strip common Whisper / OS speech noise artifacts (`[BLANK_AUDIO]`, `[Silence]`,
/// `(coughing)`, `♪`, and any bracketed/parenthesized non-speech tags) and normalize whitespace.
pub fn scrub_transcript(raw: &str) -> String {
    if raw.trim().is_empty() {
        return String::new();
    }

    let mut stripped = String::with_capacity(raw.len());
    let mut bracket_depth = 0usize;
    let mut paren_depth = 0usize;

    for ch in raw.chars() {
        match ch {
            '[' => {
                bracket_depth += 1;
                continue;
            }
            ']' if bracket_depth > 0 => {
                bracket_depth -= 1;
                stripped.push(' ');
                continue;
            }
            '(' => {
                paren_depth += 1;
                continue;
            }
            ')' if paren_depth > 0 => {
                paren_depth -= 1;
                stripped.push(' ');
                continue;
            }
            // Drop musical note glyphs and common non-speech symbols
            '♪' | '♫' | '♬' | '♩' => {
                stripped.push(' ');
                continue;
            }
            _ => {}
        }
        if bracket_depth == 0 && paren_depth == 0 {
            stripped.push(ch);
        }
    }

    // Collapse whitespace
    let mut out = String::with_capacity(stripped.len());
    let mut prev_space = true;
    for ch in stripped.chars() {
        if ch.is_whitespace() {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(ch);
            prev_space = false;
        }
    }

    out.trim().to_string()
}
