//! Pure-Rust port of Freefall's MIT `EnergyVAD` with adaptive noise floor,
//! `300ms` pre-roll ring buffer, and **Noise Escape** for steady fan/AC hum.
//!
//! Adapted from `walidboulanouar/freefall` (`src/freefall/audio/vad.py`,
//! MIT License, Copyright (c) 2026 Freefall contributors).

use std::collections::VecDeque;

use crate::voice::mic::{frame_db, FRAME_MS, SAMPLE_RATE};

/// Configuration parameters for [`EnergyVad`].
#[derive(Debug, Clone, PartialEq)]
pub struct EnergyVadConfig {
    pub sample_rate: u32,
    pub frame_ms: u32,
    /// Required margin above adaptive `noise_db` to count as speech onset (`12.0 dB`).
    pub margin_db: f32,
    /// Absolute floor below which audio is never considered speech (`-45.0 dBFS`).
    pub min_db: f32,
    /// Consecutive speech duration required before emitting `SpeechStart` (`90ms`).
    pub start_ms: u32,
    /// Trailing quiet duration required before emitting `SpeechEnd` (`500ms`).
    pub hangover_ms: u32,
    /// Number of recent frames retained in the pre-roll ring buffer (`10` frames = `300ms`).
    pub preroll_frames: usize,
    /// Exponential moving average smoothing factor for `noise_db` (`0.05` -> `0.95/0.05`).
    pub noise_alpha: f32,
    /// Initial assumed ambient noise floor (`-55.0 dBFS`).
    pub initial_noise_db: f32,
    /// Duration of steady elevated energy that triggers Noise Escape (`750ms`).
    pub noise_escape_ms: u32,
    /// Minimum elevation above `noise_db` required to evaluate Noise Escape (`10.0 dB`).
    pub noise_escape_db: f32,
    /// Maximum peak-to-peak dB spread considered "steady" background noise (`6.0 dB`).
    pub noise_steady_db: f32,
    /// Hard safety ceiling on a single utterance (`30_000ms`).
    pub max_utterance_ms: u32,
}

impl Default for EnergyVadConfig {
    fn default() -> Self {
        Self {
            sample_rate: SAMPLE_RATE,
            frame_ms: FRAME_MS,
            margin_db: 12.0,
            min_db: -45.0,
            start_ms: 90,
            hangover_ms: 500,
            preroll_frames: 10,
            noise_alpha: 0.05,
            initial_noise_db: -55.0,
            noise_escape_ms: 750,
            noise_escape_db: 10.0,
            noise_steady_db: 6.0,
            max_utterance_ms: 30_000,
        }
    }
}

/// Output event emitted by [`EnergyVad::process_frame`] on each `30ms` audio frame.
#[derive(Debug, Clone, PartialEq)]
pub enum VadEvent {
    /// Ambient quiet; no active utterance.
    Silence,
    /// Speech onset confirmed (`>= start_ms`). Includes `preroll` frames leading into speech.
    SpeechStart { preroll: Vec<Vec<i16>> },
    /// Active utterance continues (either active speech or within hangover window).
    SpeechContinue,
    /// Utterance closed cleanly (`escaped_noise == true` when closed by Noise Escape).
    SpeechEnd { escaped_noise: bool },
}

/// Adaptive energy-based Voice Activity Detector with Noise Escape.
#[derive(Debug, Clone)]
pub struct EnergyVad {
    cfg: EnergyVadConfig,
    noise_db: f32,
    speaking: bool,
    onset_ms: u32,
    quiet_ms: u32,
    utterance_ms: u32,
    preroll: VecDeque<Vec<i16>>,
    recent_db: VecDeque<f32>,
}

impl Default for EnergyVad {
    fn default() -> Self {
        Self::with_defaults()
    }
}

impl EnergyVad {
    pub fn new(cfg: EnergyVadConfig) -> Self {
        let noise_db = cfg.initial_noise_db;
        let escape_cap = Self::escape_window_frames(&cfg);
        Self {
            preroll: VecDeque::with_capacity(cfg.preroll_frames.max(1)),
            recent_db: VecDeque::with_capacity(escape_cap),
            noise_db,
            speaking: false,
            onset_ms: 0,
            quiet_ms: 0,
            utterance_ms: 0,
            cfg,
        }
    }

    pub fn with_defaults() -> Self {
        Self::new(EnergyVadConfig::default())
    }

    #[inline]
    fn escape_window_frames(cfg: &EnergyVadConfig) -> usize {
        let frame_ms = cfg.frame_ms.max(1);
        cfg.noise_escape_ms.div_ceil(frame_ms).max(1) as usize
    }

    /// Reset utterance state while keeping the learned ambient noise floor.
    pub fn reset(&mut self) {
        self.speaking = false;
        self.onset_ms = 0;
        self.quiet_ms = 0;
        self.utterance_ms = 0;
        self.preroll.clear();
        self.recent_db.clear();
    }

    /// Reset both utterance state and adaptive noise floor back to defaults.
    pub fn full_reset(&mut self) {
        self.reset();
        self.noise_db = self.cfg.initial_noise_db;
    }

    #[inline]
    pub fn is_speaking(&self) -> bool {
        self.speaking
    }

    #[inline]
    pub fn noise_db(&self) -> f32 {
        self.noise_db
    }

    #[inline]
    pub fn threshold_db(&self) -> f32 {
        (self.noise_db + self.cfg.margin_db).max(self.cfg.min_db)
    }

    #[inline]
    pub fn quiet_ms(&self) -> u32 {
        self.quiet_ms
    }

    #[inline]
    pub fn utterance_ms(&self) -> u32 {
        self.utterance_ms
    }

    /// Process one `30ms` PCM16 audio frame.
    pub fn process_frame(&mut self, samples: &[i16]) -> VadEvent {
        let db = frame_db(samples);
        self.process_db(db, samples)
    }

    /// Process a frame with a precomputed `dBFS` level (also simplifies deterministic unit tests).
    pub fn process_db(&mut self, db: f32, samples: &[i16]) -> VadEvent {
        let frame_ms = self.cfg.frame_ms.max(1);
        let threshold = self.threshold_db();
        let is_speech = db >= threshold;

        if !self.speaking {
            // Retain up to `preroll_frames` (300ms) leading into speech onset.
            if self.cfg.preroll_frames > 0 {
                if self.preroll.len() >= self.cfg.preroll_frames {
                    self.preroll.pop_front();
                }
                self.preroll.push_back(samples.to_vec());
            }

            if is_speech {
                self.onset_ms = self.onset_ms.saturating_add(frame_ms);
                if self.onset_ms >= self.cfg.start_ms {
                    self.speaking = true;
                    self.onset_ms = 0;
                    self.quiet_ms = 0;
                    self.utterance_ms = frame_ms;
                    self.recent_db.clear();
                    self.recent_db.push_back(db);
                    let preroll: Vec<Vec<i16>> = self.preroll.drain(..).collect();
                    return VadEvent::SpeechStart { preroll };
                }
            } else {
                self.onset_ms = 0;
                // Adapt noise floor smoothly during silence: `0.95 * noise_db + 0.05 * db`.
                let alpha = self.cfg.noise_alpha.clamp(0.0, 1.0);
                self.noise_db = (1.0 - alpha) * self.noise_db + alpha * db;
            }
            return VadEvent::Silence;
        }

        // Active utterance state
        self.utterance_ms = self.utterance_ms.saturating_add(frame_ms);

        // Track sliding window for Noise Escape (detects steady fan/AC hum).
        let escape_cap = Self::escape_window_frames(&self.cfg);
        if self.recent_db.len() >= escape_cap {
            self.recent_db.pop_front();
        }
        self.recent_db.push_back(db);

        if is_speech {
            self.quiet_ms = 0;
        } else {
            self.quiet_ms = self.quiet_ms.saturating_add(frame_ms);
            if self.quiet_ms >= self.cfg.hangover_ms {
                self.speaking = false;
                self.quiet_ms = 0;
                self.utterance_ms = 0;
                self.recent_db.clear();
                return VadEvent::SpeechEnd {
                    escaped_noise: false,
                };
            }
        }

        // Noise Escape: if energy stays elevated and steady for `noise_escape_ms` (750ms),
        // promote the steady floor to `noise_db` and end the stuck utterance immediately.
        if self.recent_db.len() >= escape_cap {
            let mut min_v = f32::INFINITY;
            let mut max_v = f32::NEG_INFINITY;
            let mut sum = 0.0_f32;
            for &v in &self.recent_db {
                if v < min_v {
                    min_v = v;
                }
                if v > max_v {
                    max_v = v;
                }
                sum += v;
            }
            let avg = sum / self.recent_db.len() as f32;
            let spread = max_v - min_v;
            if avg >= self.noise_db + self.cfg.noise_escape_db
                && spread <= self.cfg.noise_steady_db
            {
                self.noise_db = avg;
                self.speaking = false;
                self.quiet_ms = 0;
                self.utterance_ms = 0;
                self.recent_db.clear();
                return VadEvent::SpeechEnd {
                    escaped_noise: true,
                };
            }
        }

        if self.utterance_ms >= self.cfg.max_utterance_ms {
            self.speaking = false;
            self.quiet_ms = 0;
            self.utterance_ms = 0;
            self.recent_db.clear();
            return VadEvent::SpeechEnd {
                escaped_noise: false,
            };
        }

        VadEvent::SpeechContinue
    }
}
