//! Zero-cost, zero-API-key Live Voice Control engine for Aether v4.0.
//!
//! Pipeline:
//! `Win32 waveInOpen (16 kHz PCM16 mono, 30ms)` -> perceptual RMS -> `PhysicsEngine::set_listening_rms`
//! -> `EnergyVAD` (adaptive floor + `300ms` pre-roll + `750ms` Noise Escape)
//! -> speculative `EarlyTranscriber` (`250ms` pause) -> `TieredStt` (Tier 2 loopback `whisper.cpp`
//! or Tier 1 built-in Windows 11 WinRT `SpeechRecognizer`) -> `PromptSubmitRequest`.

pub mod early;
pub mod mic;
pub mod stt;
pub mod vad;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use crate::config::ConfigStore;
use crate::physics::SharedPhysics;
use crate::protocol::{PromptSubmitRequest, VoiceState};

use self::early::{heard_speech, scrub_transcript, EarlyDecision, EarlyTranscriber, DEFAULT_HEARD_SPEECH_MIN_DB};
use self::mic::{frame_db, frame_level};
use self::stt::{TieredStt, VoiceStt};
use self::vad::{EnergyVad, VadEvent};

struct VoiceRuntime {
    state: VoiceState,
    vad: EnergyVad,
    early: EarlyTranscriber,
    pcm_buffer: Vec<i16>,
    frame_dbs: Vec<f32>,
    last_partial: String,
}

impl Default for VoiceRuntime {
    fn default() -> Self {
        Self {
            state: VoiceState::Idle,
            vad: EnergyVad::with_defaults(),
            early: EarlyTranscriber::with_defaults(),
            pcm_buffer: Vec::new(),
            frame_dbs: Vec::new(),
            last_partial: String::new(),
        }
    }
}

/// Thread-safe handle to Aether v4.0's Push-to-Talk & Live Voice pipeline.
#[derive(Clone)]
pub struct VoiceEngine {
    config: ConfigStore,
    physics: SharedPhysics,
    stt: Arc<dyn VoiceStt>,
    on_transcript: Arc<dyn Fn(PromptSubmitRequest) + Send + Sync + 'static>,
    ptt_active: Arc<AtomicBool>,
    shutdown_flag: Arc<AtomicBool>,
    inner: Arc<Mutex<VoiceRuntime>>,
}

impl VoiceEngine {
    /// Construct a new `VoiceEngine` using the default auto-selecting `TieredStt`.
    pub fn new(
        config: ConfigStore,
        physics: SharedPhysics,
        on_transcript: Arc<dyn Fn(PromptSubmitRequest) + Send + Sync + 'static>,
    ) -> Self {
        Self::with_stt(config, physics, Arc::new(TieredStt::default_system()), on_transcript)
    }

    /// Construct a `VoiceEngine` with an explicit [`VoiceStt`] backend (ideal for testing).
    pub fn with_stt(
        config: ConfigStore,
        physics: SharedPhysics,
        stt: Arc<dyn VoiceStt>,
        on_transcript: Arc<dyn Fn(PromptSubmitRequest) + Send + Sync + 'static>,
    ) -> Self {
        Self {
            config,
            physics,
            stt,
            on_transcript,
            ptt_active: Arc::new(AtomicBool::new(false)),
            shutdown_flag: Arc::new(AtomicBool::new(false)),
            inner: Arc::new(Mutex::new(VoiceRuntime::default())),
        }
    }

    /// Current live [`VoiceState`] for the Liquid Glass Prompt Bar & cursor listening rings.
    pub fn state(&self) -> VoiceState {
        self.inner
            .lock()
            .map(|g| g.state.clone())
            .unwrap_or(VoiceState::Idle)
    }

    /// Start Push-to-Talk listening (`Ctrl+Space` press or Mic orb click).
    pub fn begin_ptt(&self) {
        if self.shutdown_flag.load(Ordering::Acquire) || !self.config.voice_enabled() {
            return;
        }
        if self.ptt_active.swap(true, Ordering::AcqRel) {
            return;
        }

        if let Ok(mut rt) = self.inner.lock() {
            rt.vad.reset();
            rt.early.reset();
            rt.pcm_buffer.clear();
            rt.frame_dbs.clear();
            rt.last_partial.clear();
            rt.state = VoiceState::Listening {
                rms: 0.0,
                partial_text: String::new(),
            };
        }

        if let Ok(mut eng) = self.physics.lock() {
            eng.set_listening_rms(0.0);
        }

        // On Windows, spawn a lightweight capture thread reading 30ms frames from `waveInOpen`
        // until `end_ptt()` or `shutdown()` flips `ptt_active` off.
        #[cfg(windows)]
        {
            let engine = self.clone();
            std::thread::Builder::new()
                .name("aether-voice-mic".to_string())
                .spawn(move || {
                    let mut mic = match mic::open_default_mic() {
                        Ok(m) => m,
                        Err(err) => {
                            engine.set_error(err);
                            return;
                        }
                    };
                    while engine.ptt_active.load(Ordering::Acquire)
                        && !engine.shutdown_flag.load(Ordering::Acquire)
                    {
                        if let Some(frame) = mic.next_frame() {
                            engine.feed_pcm_frame(&frame.samples);
                        } else {
                            break;
                        }
                    }
                    mic.stop();
                })
                .ok();
        }
    }

    /// End Push-to-Talk listening (`Ctrl+Space` release), finalize transcription, and emit
    /// a [`PromptSubmitRequest`] (`from_voice: true`).
    pub fn end_ptt(&self) {
        if !self.ptt_active.swap(false, Ordering::AcqRel) {
            return;
        }

        if let Ok(mut eng) = self.physics.lock() {
            eng.set_listening_rms(0.0);
        }

        // Pull snapshot out before running potentially blocking STT.
        let (early_draft, pcm, had_speech) = match self.inner.lock() {
            Ok(mut rt) => {
                rt.state = VoiceState::Transcribing;
                let draft = rt.early.take_valid_draft();
                let pcm = std::mem::take(&mut rt.pcm_buffer);
                let frame_dbs = std::mem::take(&mut rt.frame_dbs);
                let spoke = heard_speech(&frame_dbs, DEFAULT_HEARD_SPEECH_MIN_DB);
                (draft, pcm, spoke)
            }
            Err(_) => return,
        };

        let final_text = if let Some(draft) = early_draft {
            draft
        } else if !pcm.is_empty() && !had_speech {
            // Pure silence: skip STT entirely.
            String::new()
        } else {
            let inner_ref = Arc::clone(&self.inner);
            let on_partial = move |partial: &str| {
                let cleaned = scrub_transcript(partial);
                if cleaned.is_empty() {
                    return;
                }
                if let Ok(mut rt) = inner_ref.lock() {
                    rt.last_partial = cleaned.clone();
                    if matches!(rt.state, VoiceState::Listening { .. }) {
                        let rms = rt.state.rms();
                        rt.state = VoiceState::Listening {
                            rms,
                            partial_text: cleaned,
                        };
                    }
                }
            };
            match self.stt.transcribe_pcm(&pcm, Some(&on_partial)) {
                Ok(raw) => scrub_transcript(&raw),
                Err(err) => {
                    self.set_error(err);
                    return;
                }
            }
        };

        if let Ok(mut rt) = self.inner.lock() {
            rt.state = VoiceState::Idle;
            rt.last_partial.clear();
        }

        if !final_text.is_empty() {
            let req = PromptSubmitRequest {
                text: final_text,
                mode: Some(self.config.mode()),
                quick_task_id: None,
                from_voice: true,
            };
            (self.on_transcript)(req);
        }
    }

    /// Toggle listening on/off (used by clicking the Prompt Bar Mic orb or `IpcCommand::ToggleVoice`).
    pub fn toggle_listening(&self) -> VoiceState {
        if self.ptt_active.load(Ordering::Acquire) {
            self.end_ptt();
        } else {
            self.begin_ptt();
        }
        self.state()
    }

    /// Stop any active capture immediately and reset listening cues.
    pub fn shutdown(&self) {
        self.shutdown_flag.store(true, Ordering::Release);
        self.ptt_active.store(false, Ordering::Release);
        if let Ok(mut eng) = self.physics.lock() {
            eng.set_listening_rms(0.0);
        }
        if let Ok(mut rt) = self.inner.lock() {
            rt.state = VoiceState::Idle;
            rt.vad.reset();
            rt.early.reset();
            rt.pcm_buffer.clear();
            rt.frame_dbs.clear();
            rt.last_partial.clear();
        }
    }

    /// Process a single `30ms` mono PCM16 audio frame through RMS metering, `EnergyVad`,
    /// and speculative `EarlyTranscriber`.
    pub fn feed_pcm_frame(&self, samples: &[i16]) {
        if samples.is_empty() || !self.ptt_active.load(Ordering::Acquire) {
            return;
        }

        let db = frame_db(samples);
        let level = frame_level(samples);

        if let Ok(mut eng) = self.physics.lock() {
            eng.set_listening_rms(level);
        }

        let speculative_job = if let Ok(mut rt) = self.inner.lock() {
            rt.frame_dbs.push(db);
            let event = rt.vad.process_db(db, samples);
            match event {
                VadEvent::SpeechStart { preroll } => {
                    for pre in preroll {
                        rt.pcm_buffer.extend_from_slice(&pre);
                    }
                    rt.pcm_buffer.extend_from_slice(samples);
                }
                VadEvent::SpeechContinue | VadEvent::SpeechEnd { .. } => {
                    rt.pcm_buffer.extend_from_slice(samples);
                }
                VadEvent::Silence => {}
            }

            let noise_db = rt.vad.noise_db();
            let total_samples = rt.pcm_buffer.len();
            let decision = rt.early.observe_frame(db, noise_db, total_samples);

            let partial = rt.last_partial.clone();
            rt.state = VoiceState::Listening {
                rms: level,
                partial_text: partial,
            };

            if decision == EarlyDecision::TriggerDraft && total_samples > 0 {
                Some((rt.pcm_buffer.clone(), total_samples, noise_db))
            } else {
                None
            }
        } else {
            None
        };

        // Run speculative draft STT outside the mutex.
        if let Some((pcm_snap, audio_len, noise_db)) = speculative_job {
            let stt = Arc::clone(&self.stt);
            let inner = Arc::clone(&self.inner);
            if let Ok(raw) = stt.transcribe_pcm(&pcm_snap, None) {
                if let Ok(mut rt) = inner.lock() {
                    if let Some(clean) = rt.early.store_draft(&raw, audio_len, noise_db) {
                        rt.last_partial = clean.clone();
                        if matches!(rt.state, VoiceState::Listening { .. }) {
                            let rms = rt.state.rms();
                            rt.state = VoiceState::Listening {
                                rms,
                                partial_text: clean,
                            };
                        }
                    }
                }
            }
        }
    }

    fn set_error(&self, err: String) {
        if let Ok(mut eng) = self.physics.lock() {
            eng.set_listening_rms(0.0);
        }
        if let Ok(mut rt) = self.inner.lock() {
            rt.state = VoiceState::Error(err);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::AetherConfig;
    use crate::physics::PhysicsEngine;
    use crate::protocol::OperatingMode;
    use crate::voice::mic::{db_to_level, encode_wav_pcm16_mono, SAMPLES_PER_FRAME};
    use crate::voice::stt::{is_strict_loopback_url, MockStt};

    fn tone_frame(amp: i16) -> Vec<i16> {
        vec![amp; SAMPLES_PER_FRAME]
    }

    #[test]
    fn perceptual_rms_math_matches_freefall_curve() {
        let silent = tone_frame(0);
        assert!(frame_level(&silent) <= 0.001);

        let loud = tone_frame(32_767);
        assert!((frame_level(&loud) - 1.0).abs() < 0.01);

        assert_eq!(db_to_level(-50.0), 0.0);
        assert_eq!(db_to_level(-25.0), 0.5);
        assert_eq!(db_to_level(0.0), 1.0);
        assert_eq!(db_to_level(-90.0), 0.0);
        assert_eq!(db_to_level(10.0), 1.0);
    }

    #[test]
    fn wav_encoder_produces_valid_pcm16_mono_header() {
        let pcm = vec![0i16, 1000, -1000, 32000];
        let wav = encode_wav_pcm16_mono(&pcm, 16_000);
        assert_eq!(wav.len(), 44 + pcm.len() * 2);
        assert_eq!(&wav[0..4], b"RIFF");
        assert_eq!(&wav[8..12], b"WAVE");
        assert_eq!(&wav[12..16], b"fmt ");
        assert_eq!(&wav[36..40], b"data");
    }

    #[test]
    fn energy_vad_handles_preroll_onset_hangover_and_noise_escape() {
        let mut vad = EnergyVad::with_defaults();
        let quiet = tone_frame(2); // ~ -84 dBFS
        let speech = tone_frame(3000); // ~ -20 dBFS

        // 5 quiet frames populate pre-roll
        for _ in 0..5 {
            assert_eq!(vad.process_frame(&quiet), VadEvent::Silence);
        }

        // Speech onset requires 90ms (3 frames at 30ms)
        assert_eq!(vad.process_frame(&speech), VadEvent::Silence);
        assert_eq!(vad.process_frame(&speech), VadEvent::Silence);
        match vad.process_frame(&speech) {
            VadEvent::SpeechStart { preroll } => {
                assert_eq!(preroll.len(), 8); // 5 quiet + 3 onset frames
            }
            other => panic!("Expected SpeechStart, got {other:?}"),
        }
        assert!(vad.is_speaking());

        // Hangover closes after 500ms (~17 quiet frames of 30ms)
        let mut ended = false;
        for _ in 0..20 {
            if let VadEvent::SpeechEnd { escaped_noise } = vad.process_frame(&quiet) {
                assert!(!escaped_noise);
                ended = true;
                break;
            }
        }
        assert!(ended, "Expected SpeechEnd after hangover");

        // Noise Escape: steady elevated fan hum (~ -30 dBFS) for 750ms (25 frames) closes utterance
        let fan = tone_frame(1000);
        let mut escaped = false;
        for _ in 0..40 {
            if let VadEvent::SpeechEnd { escaped_noise } = vad.process_frame(&fan) {
                if escaped_noise {
                    escaped = true;
                    break;
                }
            }
        }
        assert!(escaped, "Expected Noise Escape to close steady fan hum");
    }

    #[test]
    fn early_transcriber_scrubs_artifacts_and_invalidates_on_resumed_speech() {
        assert_eq!(scrub_transcript("[BLANK_AUDIO]  (coughing) ♪"), "");
        assert_eq!(
            scrub_transcript("[Silence] open youtube ♪ (sighing) lofi beats"),
            "open youtube lofi beats"
        );

        let mut early = EarlyTranscriber::with_defaults();
        // Initial speech
        assert_eq!(early.observe_frame(-25.0, -55.0, 480), EarlyDecision::Wait);

        // 250ms trailing quiet (9 frames * 30ms = 270ms) triggers draft
        let mut triggered = false;
        for _ in 0..10 {
            if early.observe_frame(-70.0, -55.0, 4800) == EarlyDecision::TriggerDraft {
                triggered = true;
                break;
            }
        }
        assert!(triggered);

        let saved = early.store_draft("click [Silence] Save", 4800, -55.0);
        assert_eq!(saved.as_deref(), Some("click Save"));
        assert!(early.has_valid_draft());

        // Trailing soft speech above continuation threshold (-52 dBFS) invalidates draft
        assert_eq!(
            early.observe_frame(-46.0, -55.0, 5280),
            EarlyDecision::Invalidated
        );
        assert!(!early.has_valid_draft());
        assert_eq!(early.take_valid_draft(), None);
    }

    #[test]
    fn loopback_url_guard_rejects_remote_hosts() {
        assert!(is_strict_loopback_url("http://127.0.0.1:8178/v1/audio/transcriptions"));
        assert!(is_strict_loopback_url("http://localhost:8178/v1/audio/transcriptions"));
        assert!(is_strict_loopback_url("http://[::1]:8178/v1/audio/transcriptions"));
        assert!(!is_strict_loopback_url("https://api.openai.com/v1/audio/transcriptions"));
        assert!(!is_strict_loopback_url("http://192.168.1.50:8178/v1/audio/transcriptions"));
        assert!(!is_strict_loopback_url("http://user:pass@127.0.0.1:8178/v1/audio/transcriptions"));
    }

    #[test]
    fn voice_engine_ptt_lifecycle_emits_transcript_and_updates_physics_rms() {
        let cfg = ConfigStore::new_in_memory(AetherConfig {
            mode: OperatingMode::Skydive,
            ..AetherConfig::default()
        });
        let physics = PhysicsEngine::shared_with_mode(1920, 1080, OperatingMode::Skydive);
        let mock_stt = Arc::new(MockStt::new());
        mock_stt.push_transcript("[BLANK_AUDIO] search youtube for rust");

        let emitted: Arc<Mutex<Vec<PromptSubmitRequest>>> = Arc::new(Mutex::new(Vec::new()));
        let emitted_cb = Arc::clone(&emitted);
        let engine = VoiceEngine::with_stt(
            cfg,
            Arc::clone(&physics),
            mock_stt.clone(),
            Arc::new(move |req| {
                emitted_cb.lock().unwrap().push(req);
            }),
        );

        assert_eq!(engine.state(), VoiceState::Idle);
        engine.begin_ptt();
        assert!(engine.state().is_listening());

        // Feed loud speech frames -> physics listening_rms must rise above 0
        let speech = tone_frame(4000);
        for _ in 0..4 {
            engine.feed_pcm_frame(&speech);
        }
        assert!(physics.lock().unwrap().listening_rms() > 0.3);

        // Feed trailing quiet so EarlyTranscriber triggers speculative draft
        let quiet = tone_frame(2);
        for _ in 0..10 {
            engine.feed_pcm_frame(&quiet);
        }
        assert_eq!(mock_stt.call_count(), 1);
        assert_eq!(
            engine.state().partial_text(),
            Some("search youtube for rust")
        );

        // Release PTT: uses validated early draft (no second STT call!) and resets RMS to 0
        engine.end_ptt();
        assert_eq!(mock_stt.call_count(), 1);
        assert_eq!(engine.state(), VoiceState::Idle);
        assert_eq!(physics.lock().unwrap().listening_rms(), 0.0);

        let captured = emitted.lock().unwrap();
        assert_eq!(captured.len(), 1);
        assert_eq!(captured[0].text, "search youtube for rust");
        assert_eq!(captured[0].mode, Some(OperatingMode::Skydive));
        assert!(captured[0].from_voice);
    }
}
