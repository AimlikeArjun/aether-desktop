//! Zero-cost, zero-API-key Live Voice Control engine for Aether v5.0.
//!
//! Starts **OFF** on boot (`VoiceState::Idle`, microphone closed). When the user starts a
//! Live Voice Call from the Main Menu (or holds PTT `Ctrl+Space`), streams audio through:
//! `Win32 waveInOpen (16 kHz PCM16 mono, 30ms)` -> perceptual RMS -> `PhysicsEngine::set_listening_rms`
//! -> continuous hands-free `EnergyVAD` + `EarlyTranscriber` + `TieredStt` (loopback `whisper.cpp`
//! or built-in Windows 11 WinRT `SpeechRecognizer`) -> instant `<1ms` stop + `PromptSubmitRequest`.

pub mod early;
pub mod mic;
pub mod speaker;
pub mod stt;
pub mod vad;

#[cfg(windows)]
use std::time::Duration;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};

use crate::config::ConfigStore;
use crate::physics::SharedPhysics;
use crate::protocol::{PromptSubmitRequest, VoiceState};

use self::early::{
    heard_speech, scrub_transcript, EarlyDecision, EarlyTranscriber, DEFAULT_HEARD_SPEECH_MIN_DB,
};
use self::mic::{frame_db, frame_level, SAMPLE_RATE};
use self::stt::{TieredStt, VoiceStt};
use self::vad::{EnergyVad, VadEvent};

/// Maximum buffered PCM samples per hands-free utterance (`15s` at `16 kHz`).
const CALL_MAX_UTTERANCE_SAMPLES: usize = (SAMPLE_RATE as usize) * 15;

type StateCallback = Arc<dyn Fn(VoiceState) + Send + Sync + 'static>;

struct VoiceRuntime {
    state: VoiceState,
    vad: EnergyVad,
    early: EarlyTranscriber,
    pcm_buffer: Vec<i16>,
    frame_dbs: Vec<f32>,
    last_partial: String,
    state_cb: Option<StateCallback>,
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
            state_cb: None,
        }
    }
}

/// Thread-safe handle to Aether v5.0's Push-to-Talk & Continuous Hands-Free Live Voice Call engine.
#[derive(Clone)]
pub struct VoiceEngine {
    config: ConfigStore,
    physics: SharedPhysics,
    stt: Arc<dyn VoiceStt>,
    on_transcript: Arc<dyn Fn(PromptSubmitRequest) + Send + Sync + 'static>,
    ptt_active: Arc<AtomicBool>,
    call_active: Arc<AtomicBool>,
    muted: Arc<AtomicBool>,
    call_generation: Arc<AtomicU64>,
    call_wakeup: Arc<(Mutex<u64>, Condvar)>,
    shutdown_flag: Arc<AtomicBool>,
    inner: Arc<Mutex<VoiceRuntime>>,
}

impl VoiceEngine {
    /// Construct a new `VoiceEngine` using the default auto-selecting `TieredStt`.
    /// Always starts **OFF** (`VoiceState::Idle`, no microphone opened).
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
            call_active: Arc::new(AtomicBool::new(false)),
            muted: Arc::new(AtomicBool::new(false)),
            call_generation: Arc::new(AtomicU64::new(0)),
            call_wakeup: Arc::new((Mutex::new(0), Condvar::new())),
            shutdown_flag: Arc::new(AtomicBool::new(false)),
            inner: Arc::new(Mutex::new(VoiceRuntime::default())),
        }
    }

    /// Register a callback fired whenever [`VoiceState`] updates (always invoked outside mutex lock).
    pub fn set_state_callback(&self, cb: StateCallback) {
        if let Ok(mut rt) = self.inner.lock() {
            rt.state_cb = Some(cb);
        }
    }

    /// Current live [`VoiceState`] for the floating translucent Voice Pill & cursor rings.
    pub fn state(&self) -> VoiceState {
        self.inner
            .lock()
            .map(|g| g.state.clone())
            .unwrap_or(VoiceState::Idle)
    }

    #[inline]
    pub fn is_call_active(&self) -> bool {
        self.call_active.load(Ordering::Acquire)
    }

    #[inline]
    pub fn is_muted(&self) -> bool {
        self.muted.load(Ordering::Acquire)
    }

    fn set_state(&self, next: VoiceState) {
        let cb = if let Ok(mut rt) = self.inner.lock() {
            rt.state = next.clone();
            rt.state_cb.clone()
        } else {
            None
        };
        if let Some(f) = cb {
            f(next);
        }
    }

    fn notify_call_workers(&self) {
        let (lock, cv) = &*self.call_wakeup;
        if let Ok(mut seq) = lock.lock() {
            *seq = seq.wrapping_add(1);
            cv.notify_all();
        }
    }

    /// Start continuous hands-free Live Voice Call (toggled from Main Menu or Tray).
    pub fn start_call(&self) -> VoiceState {
        if self.shutdown_flag.load(Ordering::Acquire) {
            return self.state();
        }
        if self.call_active.load(Ordering::Acquire) {
            return self.state();
        }

        // End any lingering PTT capture before switching into continuous call mode.
        self.ptt_active.store(false, Ordering::Release);
        self.muted.store(false, Ordering::Release);
        self.call_active.store(true, Ordering::Release);
        let generation = self.call_generation.fetch_add(1, Ordering::AcqRel) + 1;

        if let Ok(mut rt) = self.inner.lock() {
            rt.vad.reset();
            rt.early.reset();
            rt.pcm_buffer.clear();
            rt.frame_dbs.clear();
            rt.last_partial.clear();
        }
        if let Ok(mut eng) = self.physics.lock() {
            eng.set_listening_rms(0.0);
        }

        let listening = VoiceState::Listening {
            rms: 0.0,
            partial_text: String::new(),
        };
        self.set_state(listening.clone());

        #[cfg(windows)]
        {
            self.spawn_windows_call_workers(generation);
        }
        #[cfg(not(windows))]
        {
            let _ = generation;
        }

        listening
    }

    /// End the continuous Live Voice Call immediately, releasing microphone handles cleanly.
    pub fn end_call(&self) -> VoiceState {
        let was_active = self.call_active.swap(false, Ordering::AcqRel);
        self.muted.store(false, Ordering::Release);
        self.call_generation.fetch_add(1, Ordering::AcqRel);
        self.notify_call_workers();

        if let Ok(mut eng) = self.physics.lock() {
            eng.set_listening_rms(0.0);
        }
        if let Ok(mut rt) = self.inner.lock() {
            rt.vad.reset();
            rt.early.reset();
            rt.pcm_buffer.clear();
            rt.frame_dbs.clear();
            rt.last_partial.clear();
        }
        if was_active || self.state().is_call_open() {
            self.set_state(VoiceState::Idle);
        }
        VoiceState::Idle
    }

    /// Toggle continuous Live Voice Call ON/OFF.
    pub fn toggle_call(&self) -> VoiceState {
        if self.is_call_active() {
            self.end_call()
        } else {
            self.start_call()
        }
    }

    /// Mute or unmute microphone input while keeping the Live Voice Call open.
    pub fn set_muted(&self, muted: bool) -> VoiceState {
        if !self.is_call_active() {
            self.muted.store(false, Ordering::Release);
            return self.state();
        }
        self.muted.store(muted, Ordering::Release);
        self.notify_call_workers();

        if muted {
            if let Ok(mut eng) = self.physics.lock() {
                eng.set_listening_rms(0.0);
            }
            if let Ok(mut rt) = self.inner.lock() {
                rt.vad.reset();
                rt.early.reset();
                rt.pcm_buffer.clear();
                rt.frame_dbs.clear();
                rt.last_partial.clear();
            }
            let st = VoiceState::Muted;
            self.set_state(st.clone());
            st
        } else {
            let st = VoiceState::Listening {
                rms: 0.0,
                partial_text: String::new(),
            };
            self.set_state(st.clone());
            st
        }
    }

    /// Toggle mute state during an active Live Voice Call.
    pub fn toggle_mute(&self) -> VoiceState {
        if !self.is_call_active() {
            return self.state();
        }
        self.set_muted(!self.is_muted())
    }

    /// Feed one `30ms` mono PCM16 audio frame into continuous hands-free Live Voice VAD.
    ///
    /// Keeps the call open across consecutive utterances, triggers `<50ms` emergency stop on
    /// speculative stop words, and silences audio cleanly while muted.
    pub fn feed_call_pcm_frame(&self, samples: &[i16]) {
        if samples.is_empty()
            || !self.call_active.load(Ordering::Acquire)
            || self.muted.load(Ordering::Acquire)
            || self.shutdown_flag.load(Ordering::Acquire)
        {
            if let Ok(mut eng) = self.physics.lock() {
                eng.set_listening_rms(0.0);
            }
            return;
        }

        let db = frame_db(samples);
        let level = frame_level(samples);
        if let Ok(mut eng) = self.physics.lock() {
            eng.set_listening_rms(level);
        }

        let mut speculative_job: Option<(Vec<i16>, usize, f32)> = None;
        let mut finalize_job: Option<(Option<String>, Vec<i16>, bool)> = None;
        let mut live_partial = String::new();

        if let Ok(mut rt) = self.inner.lock() {
            rt.frame_dbs.push(db);
            let event = rt.vad.process_db(db, samples);
            match event {
                VadEvent::SpeechStart { preroll } => {
                    for pre in preroll {
                        if rt.pcm_buffer.len() < CALL_MAX_UTTERANCE_SAMPLES {
                            rt.pcm_buffer.extend_from_slice(&pre);
                        }
                    }
                    if rt.pcm_buffer.len() < CALL_MAX_UTTERANCE_SAMPLES {
                        rt.pcm_buffer.extend_from_slice(samples);
                    }
                }
                VadEvent::SpeechContinue => {
                    if rt.pcm_buffer.len() < CALL_MAX_UTTERANCE_SAMPLES {
                        rt.pcm_buffer.extend_from_slice(samples);
                    }
                }
                VadEvent::SpeechEnd { .. } => {
                    if rt.pcm_buffer.len() < CALL_MAX_UTTERANCE_SAMPLES {
                        rt.pcm_buffer.extend_from_slice(samples);
                    }
                    let draft = rt.early.take_valid_draft();
                    let pcm = std::mem::take(&mut rt.pcm_buffer);
                    let frame_dbs = std::mem::take(&mut rt.frame_dbs);
                    let spoke = heard_speech(&frame_dbs, DEFAULT_HEARD_SPEECH_MIN_DB);
                    rt.vad.reset();
                    rt.early.reset();
                    rt.last_partial.clear();
                    finalize_job = Some((draft, pcm, spoke));
                }
                VadEvent::Silence => {}
            }

            if finalize_job.is_none() {
                let noise_db = rt.vad.noise_db();
                let total_samples = rt.pcm_buffer.len();
                let decision = rt.early.observe_frame(db, noise_db, total_samples);
                live_partial = rt.last_partial.clone();
                if decision == EarlyDecision::TriggerDraft && total_samples > 0 {
                    speculative_job = Some((rt.pcm_buffer.clone(), total_samples, noise_db));
                }
            }
        } else {
            return;
        }

        if let Some((draft, pcm, had_speech)) = finalize_job {
            self.finalize_call_utterance(draft, pcm, had_speech);
            return;
        }

        if self.is_call_active() && !self.is_muted() && !self.shutdown_flag.load(Ordering::Acquire) {
            self.set_state(VoiceState::Listening {
                rms: level,
                partial_text: live_partial,
            });
        }

        // Speculative draft transcription runs outside the mutex.
        if let Some((pcm_snap, audio_len, noise_db)) = speculative_job {
            if let Ok(raw) = self.stt.transcribe_pcm(&pcm_snap, None) {
                let mut immediate_stop: Option<String> = None;
                let mut updated_partial: Option<String> = None;
                if let Ok(mut rt) = self.inner.lock() {
                    if let Some(clean) = rt.early.store_draft(&raw, audio_len, noise_db) {
                        if crate::instant::is_stop_command(&clean) {
                            rt.vad.reset();
                            rt.early.reset();
                            rt.pcm_buffer.clear();
                            rt.frame_dbs.clear();
                            rt.last_partial.clear();
                            immediate_stop = Some(clean);
                        } else {
                            rt.last_partial = clean.clone();
                            updated_partial = Some(clean);
                        }
                    }
                }
                if let Some(stop_cmd) = immediate_stop {
                    self.emit_voice_prompt(stop_cmd);
                    if self.is_call_active() && !self.is_muted() {
                        self.set_state(VoiceState::Listening {
                            rms: 0.0,
                            partial_text: String::new(),
                        });
                    }
                } else if let Some(clean) = updated_partial {
                    if self.is_call_active() && !self.is_muted() {
                        self.set_state(VoiceState::Listening {
                            rms: level,
                            partial_text: clean,
                        });
                    }
                }
            }
        }
    }

    fn finalize_call_utterance(
        &self,
        early_draft: Option<String>,
        pcm: Vec<i16>,
        had_speech: bool,
    ) {
        if !self.is_call_active() || self.is_muted() || self.shutdown_flag.load(Ordering::Acquire) {
            return;
        }

        let final_text = if let Some(draft) = early_draft {
            draft
        } else if pcm.is_empty() || !had_speech {
            String::new()
        } else {
            self.set_state(VoiceState::Transcribing);
            let self_ref = self.clone();
            let on_partial = move |partial: &str| {
                let cleaned = scrub_transcript(partial);
                if cleaned.is_empty() {
                    return;
                }
                if self_ref.is_call_active() && !self_ref.is_muted() {
                    self_ref.set_state(VoiceState::Listening {
                        rms: 0.0,
                        partial_text: cleaned,
                    });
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

        if !final_text.is_empty() {
            self.emit_voice_prompt(final_text);
        }

        if self.is_call_active() && !self.is_muted() && !self.shutdown_flag.load(Ordering::Acquire) {
            self.set_state(VoiceState::Listening {
                rms: 0.0,
                partial_text: String::new(),
            });
        }
    }

    fn emit_voice_prompt(&self, text: String) {
        let req = PromptSubmitRequest {
            text,
            mode: Some(self.config.mode()),
            quick_task_id: None,
            from_voice: true,
        };
        (self.on_transcript)(req);
    }

    #[cfg(windows)]
    fn spawn_windows_call_workers(&self, generation: u64) {
        let init_engine = self.clone();
        std::thread::Builder::new()
            .name("aether-voice-call-init".to_string())
            .spawn(move || {
                use std::sync::OnceLock;
                static WHISPER_PROBE: OnceLock<Mutex<Option<(std::time::Instant, bool)>>> =
                    OnceLock::new();
                let cache = WHISPER_PROBE.get_or_init(|| Mutex::new(None));
                let use_whisper = {
                    let cached = cache.lock().ok().and_then(|g| *g);
                    match cached {
                        Some((ts, ok)) if ts.elapsed() < Duration::from_secs(15) => ok,
                        _ => {
                            let ok = stt::WhisperLoopbackStt::default().probe_cached();
                            if let Ok(mut g) = cache.lock() {
                                *g = Some((std::time::Instant::now(), ok));
                            }
                            ok
                        }
                    }
                };

                if !init_engine.call_active.load(Ordering::Acquire)
                    || init_engine.call_generation.load(Ordering::Acquire) != generation
                    || init_engine.shutdown_flag.load(Ordering::Acquire)
                {
                    return;
                }

                if use_whisper {
                    // Path A: Local loopback whisper-server + EnergyVAD continuous segmentation.
                    let engine = init_engine;
                    std::thread::Builder::new()
                        .name("aether-voice-call-whisper".to_string())
                        .spawn(move || {
                            let mut mic = match mic::open_default_mic() {
                                Ok(m) => m,
                                Err(err) => {
                                    engine.set_error(format!("Mic unavailable: {err}"));
                                    return;
                                }
                            };
                            while engine.call_active.load(Ordering::Acquire)
                                && engine.call_generation.load(Ordering::Acquire) == generation
                                && !engine.shutdown_flag.load(Ordering::Acquire)
                            {
                                if let Some(frame) = mic.next_frame() {
                                    if engine.is_muted() {
                                        if let Ok(mut eng) = engine.physics.lock() {
                                            eng.set_listening_rms(0.0);
                                        }
                                    } else {
                                        engine.feed_call_pcm_frame(&frame.samples);
                                    }
                                } else {
                                    break;
                                }
                            }
                            mic.stop();
                            if let Ok(mut eng) = engine.physics.lock() {
                                eng.set_listening_rms(0.0);
                            }
                        })
                        .ok();
                    return;
                }

                // Path B: Built-in Windows 11 WinRT SpeechRecognizer + throttled RMS meter thread.
                let meter_engine = init_engine.clone();
                std::thread::Builder::new()
                    .name("aether-voice-call-meter".to_string())
                    .spawn(move || {
                        let mut mic = match mic::open_default_mic() {
                            Ok(m) => m,
                            Err(err) => {
                                tracing::warn!("Voice RMS meter mic unavailable: {err}");
                                return;
                            }
                        };
                        let mut last_ui_push = std::time::Instant::now()
                            .checked_sub(Duration::from_secs(1))
                            .unwrap_or_else(std::time::Instant::now);
                        let mut last_rms = -1.0_f32;
                        let mut last_partial_pushed = String::new();
                        while meter_engine.call_active.load(Ordering::Acquire)
                            && meter_engine.call_generation.load(Ordering::Acquire) == generation
                            && !meter_engine.shutdown_flag.load(Ordering::Acquire)
                        {
                            if let Some(frame) = mic.next_frame() {
                                if meter_engine.is_muted() {
                                    if let Ok(mut eng) = meter_engine.physics.lock() {
                                        eng.set_listening_rms(0.0);
                                    }
                                    last_rms = 0.0;
                                    continue;
                                }
                                let level = frame_level(&frame.samples);
                                if let Ok(mut eng) = meter_engine.physics.lock() {
                                    eng.set_listening_rms(level);
                                }
                                let partial = meter_engine
                                    .inner
                                    .lock()
                                    .map(|rt| rt.last_partial.clone())
                                    .unwrap_or_default();
                                let should_push = (level - last_rms).abs() > 0.03
                                    || partial != last_partial_pushed
                                    || last_ui_push.elapsed() >= Duration::from_millis(120);
                                if should_push
                                    && meter_engine.call_active.load(Ordering::Acquire)
                                    && meter_engine.call_generation.load(Ordering::Acquire)
                                        == generation
                                    && !meter_engine.is_muted()
                                    && !meter_engine.shutdown_flag.load(Ordering::Acquire)
                                {
                                    last_rms = level;
                                    last_partial_pushed = partial.clone();
                                    last_ui_push = std::time::Instant::now();
                                    meter_engine.set_state(VoiceState::Listening {
                                        rms: level,
                                        partial_text: partial,
                                    });
                                }
                            } else {
                                break;
                            }
                        }
                        mic.stop();
                        if let Ok(mut eng) = meter_engine.physics.lock() {
                            eng.set_listening_rms(0.0);
                        }
                    })
                    .ok();

                std::thread::Builder::new()
                    .name("aether-voice-call-winrt".to_string())
                    .spawn(move || {
                        run_winrt_continuous_loop(init_engine, generation);
                    })
                    .ok();
            })
            .ok();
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
        }
        self.set_state(VoiceState::Listening {
            rms: 0.0,
            partial_text: String::new(),
        });

        if let Ok(mut eng) = self.physics.lock() {
            eng.set_listening_rms(0.0);
        }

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

    /// End Push-to-Talk listening (`Ctrl+Space` release), finalize transcription off-thread so
    /// the hook notifier thread (`Esc × 2`) never blocks, and emit a [`PromptSubmitRequest`].
    pub fn end_ptt(&self) {
        if !self.ptt_active.swap(false, Ordering::AcqRel) {
            return;
        }

        if let Ok(mut eng) = self.physics.lock() {
            eng.set_listening_rms(0.0);
        }

        let (early_draft, pcm, had_speech) = match self.inner.lock() {
            Ok(mut rt) => {
                let draft = rt.early.take_valid_draft();
                let pcm = std::mem::take(&mut rt.pcm_buffer);
                let frame_dbs = std::mem::take(&mut rt.frame_dbs);
                let spoke = heard_speech(&frame_dbs, DEFAULT_HEARD_SPEECH_MIN_DB);
                (draft, pcm, spoke)
            }
            Err(_) => return,
        };

        if let Some(draft) = early_draft {
            if let Ok(mut rt) = self.inner.lock() {
                rt.last_partial.clear();
            }
            self.set_state(VoiceState::Idle);
            if !draft.is_empty() {
                self.emit_voice_prompt(draft);
            }
            return;
        }

        if pcm.is_empty() || !had_speech {
            if let Ok(mut rt) = self.inner.lock() {
                rt.last_partial.clear();
            }
            self.set_state(VoiceState::Idle);
            return;
        }

        self.set_state(VoiceState::Transcribing);
        let worker = self.clone();
        let spawned = std::thread::Builder::new()
            .name("aether-voice-ptt-stt".to_string())
            .spawn(move || {
                let self_ref = worker.clone();
                let on_partial = move |partial: &str| {
                    let cleaned = scrub_transcript(partial);
                    if cleaned.is_empty() {
                        return;
                    }
                    if let Ok(mut rt) = self_ref.inner.lock() {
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
                let final_text = match worker.stt.transcribe_pcm(&pcm, Some(&on_partial)) {
                    Ok(raw) => scrub_transcript(&raw),
                    Err(err) => {
                        worker.set_error(err);
                        return;
                    }
                };

                if let Ok(mut rt) = worker.inner.lock() {
                    rt.last_partial.clear();
                }
                if !worker.is_call_active() {
                    worker.set_state(VoiceState::Idle);
                }

                if !final_text.is_empty() {
                    worker.emit_voice_prompt(final_text);
                }
            });
        if let Err(err) = spawned {
            self.set_error(format!("Failed spawning PTT transcriber: {err}"));
        }
    }

    /// Toggle PTT listening on/off (used by `IpcCommand::ToggleVoice`).
    pub fn toggle_listening(&self) -> VoiceState {
        if self.ptt_active.load(Ordering::Acquire) {
            self.end_ptt();
        } else {
            self.begin_ptt();
        }
        self.state()
    }

    /// Stop any active call/PTT capture immediately and reset listening cues.
    pub fn shutdown(&self) {
        self.shutdown_flag.store(true, Ordering::Release);
        self.ptt_active.store(false, Ordering::Release);
        self.call_active.store(false, Ordering::Release);
        self.muted.store(false, Ordering::Release);
        self.call_generation.fetch_add(1, Ordering::AcqRel);
        self.notify_call_workers();

        if let Ok(mut eng) = self.physics.lock() {
            eng.set_listening_rms(0.0);
        }
        if let Ok(mut rt) = self.inner.lock() {
            rt.vad.reset();
            rt.early.reset();
            rt.pcm_buffer.clear();
            rt.frame_dbs.clear();
            rt.last_partial.clear();
        }
        self.set_state(VoiceState::Idle);
    }

    /// Process a single `30ms` mono PCM16 audio frame through RMS metering, `EnergyVad`,
    /// and speculative `EarlyTranscriber` (Push-to-Talk path).
    pub fn feed_pcm_frame(&self, samples: &[i16]) {
        if samples.is_empty() || !self.ptt_active.load(Ordering::Acquire) {
            return;
        }

        let db = frame_db(samples);
        let level = frame_level(samples);

        if let Ok(mut eng) = self.physics.lock() {
            eng.set_listening_rms(level);
        }

        let (speculative_job, partial) = if let Ok(mut rt) = self.inner.lock() {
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
            let job = if decision == EarlyDecision::TriggerDraft && total_samples > 0 {
                Some((rt.pcm_buffer.clone(), total_samples, noise_db))
            } else {
                None
            };
            (job, partial)
        } else {
            return;
        };

        self.set_state(VoiceState::Listening {
            rms: level,
            partial_text: partial,
        });

        // Run speculative draft STT outside the mutex.
        if let Some((pcm_snap, audio_len, noise_db)) = speculative_job {
            if let Ok(raw) = self.stt.transcribe_pcm(&pcm_snap, None) {
                let mut updated = None;
                if let Ok(mut rt) = self.inner.lock() {
                    if let Some(clean) = rt.early.store_draft(&raw, audio_len, noise_db) {
                        rt.last_partial = clean.clone();
                        if matches!(rt.state, VoiceState::Listening { .. }) {
                            updated = Some((rt.state.rms(), clean));
                        }
                    }
                }
                if let Some((rms, clean)) = updated {
                    self.set_state(VoiceState::Listening {
                        rms,
                        partial_text: clean,
                    });
                }
            }
        }
    }

    fn set_error(&self, err: String) {
        if let Ok(mut eng) = self.physics.lock() {
            eng.set_listening_rms(0.0);
        }
        self.set_state(VoiceState::Error(err));
    }
}

#[cfg(windows)]
fn run_winrt_continuous_loop(engine: VoiceEngine, generation: u64) {
    use std::sync::atomic::AtomicBool;
    use std::time::Duration;

    use windows::Foundation::{AsyncStatus, TimeSpan, TypedEventHandler};
    use windows::Media::SpeechRecognition::{
        SpeechRecognitionHypothesisGeneratedEventArgs, SpeechRecognitionResultStatus,
        SpeechRecognizer,
    };
    use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};

    let com_hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    let should_uninit = com_hr.is_ok();

    let result = (|| -> Result<(), String> {
        struct RecognizerGuard {
            recognizer: SpeechRecognizer,
            token: Option<windows::Foundation::EventRegistrationToken>,
        }
        impl Drop for RecognizerGuard {
            fn drop(&mut self) {
                if let Some(tok) = self.token.take() {
                    let _ = self.recognizer.RemoveHypothesisGenerated(tok);
                }
                let _ = self.recognizer.Close();
            }
        }

        let recognizer = SpeechRecognizer::new()
            .map_err(|_| "Enable Settings → Privacy → Speech (or run local whisper-server)".to_string())?;
        let mut guard = RecognizerGuard {
            recognizer,
            token: None,
        };

        if let Ok(timeouts) = guard.recognizer.Timeouts() {
            // 100ns ticks: InitialSilence=5s, EndSilence=380ms, Babble=0
            let _ = timeouts.SetInitialSilenceTimeout(TimeSpan {
                Duration: 5_000_0000,
            });
            let _ = timeouts.SetEndSilenceTimeout(TimeSpan {
                Duration: 3_800_000,
            });
            let _ = timeouts.SetBabbleTimeout(TimeSpan { Duration: 0 });
        }

        let compiled = guard
            .recognizer
            .CompileConstraintsAsync()
            .map_err(|e| format!("Speech constraints failed: {e}"))?
            .get()
            .map_err(|e| format!("Speech constraints wait failed: {e}"))?;
        if compiled.Status().ok() != Some(SpeechRecognitionResultStatus::Success) {
            return Err("Enable Settings → Privacy → Speech (or run local whisper-server)".to_string());
        }

        let stop_hit = Arc::new(AtomicBool::new(false));
        let hyp_engine = engine.clone();
        let hyp_stop = Arc::clone(&stop_hit);
        let token = guard
            .recognizer
            .HypothesisGenerated(&TypedEventHandler::<
                SpeechRecognizer,
                SpeechRecognitionHypothesisGeneratedEventArgs,
            >::new(move |_sender, args| {
                if !hyp_engine.call_active.load(Ordering::Acquire)
                    || hyp_engine.call_generation.load(Ordering::Acquire) != generation
                    || hyp_engine.is_muted()
                    || hyp_engine.shutdown_flag.load(Ordering::Acquire)
                {
                    return Ok(());
                }
                if let Some(a) = args.as_ref() {
                    if let Ok(hyp) = a.Hypothesis() {
                        if let Ok(hstr) = hyp.Text() {
                            let clean = scrub_transcript(&hstr.to_string());
                            if !clean.is_empty() {
                                if crate::instant::is_stop_command(&clean) {
                                    if !hyp_stop.swap(true, Ordering::AcqRel) {
                                        hyp_engine.emit_voice_prompt(clean);
                                        hyp_engine.notify_call_workers();
                                    }
                                    return Ok(());
                                }
                                let rms = hyp_engine
                                    .physics
                                    .lock()
                                    .map(|e| e.listening_rms())
                                    .unwrap_or(0.0);
                                if let Ok(mut rt) = hyp_engine.inner.lock() {
                                    rt.last_partial = clean.clone();
                                }
                                hyp_engine.set_state(VoiceState::Listening {
                                    rms,
                                    partial_text: clean,
                                });
                            }
                        }
                    }
                }
                Ok(())
            }))
            .map_err(|e| format!("HypothesisGenerated hook failed: {e}"))?;
        guard.token = Some(token);

        while engine.call_active.load(Ordering::Acquire)
            && engine.call_generation.load(Ordering::Acquire) == generation
            && !engine.shutdown_flag.load(Ordering::Acquire)
        {
            if engine.is_muted() {
                let (lock, cv) = &*engine.call_wakeup;
                if let Ok(guard) = lock.lock() {
                    let _ = cv.wait_timeout(guard, Duration::from_millis(80));
                }
                continue;
            }

            stop_hit.store(false, Ordering::Release);
            let op = match guard.recognizer.RecognizeAsync() {
                Ok(op) => op,
                Err(err) => {
                    return Err(format!("Speech recognition failed: {err}"));
                }
            };

            let mut cancelled = false;
            loop {
                let status = op.Status().unwrap_or(AsyncStatus::Error);
                if status != AsyncStatus::Started {
                    break;
                }
                if !engine.call_active.load(Ordering::Acquire)
                    || engine.call_generation.load(Ordering::Acquire) != generation
                    || engine.shutdown_flag.load(Ordering::Acquire)
                    || engine.is_muted()
                    || stop_hit.load(Ordering::Acquire)
                {
                    let _ = op.Cancel();
                    cancelled = true;
                    // Wait boundedly for WinRT to leave AsyncStatus::Started before next RecognizeAsync().
                    let cancel_deadline = std::time::Instant::now() + Duration::from_millis(400);
                    while op.Status().unwrap_or(AsyncStatus::Canceled) == AsyncStatus::Started
                        && std::time::Instant::now() < cancel_deadline
                    {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    break;
                }
                let (lock, cv) = &*engine.call_wakeup;
                if let Ok(guard) = lock.lock() {
                    let _ = cv.wait_timeout(guard, Duration::from_millis(12));
                }
            }

            if cancelled || stop_hit.load(Ordering::Acquire) {
                if let Ok(mut rt) = engine.inner.lock() {
                    rt.last_partial.clear();
                }
                continue;
            }

            if op.Status().ok() == Some(AsyncStatus::Completed) {
                if let Ok(res) = op.GetResults() {
                    if let Ok(txt) = res.Text() {
                        let clean = scrub_transcript(&txt.to_string());
                        if let Ok(mut rt) = engine.inner.lock() {
                            rt.last_partial.clear();
                        }
                        if !clean.is_empty()
                            && engine.call_active.load(Ordering::Acquire)
                            && engine.call_generation.load(Ordering::Acquire) == generation
                            && !engine.is_muted()
                        {
                            engine.emit_voice_prompt(clean);
                            engine.set_state(VoiceState::Listening {
                                rms: 0.0,
                                partial_text: String::new(),
                            });
                        }
                    }
                }
            } else {
                // Clear partial text after transient timeout/no-speech and keep listening seamlessly.
                if let Ok(mut rt) = engine.inner.lock() {
                    rt.last_partial.clear();
                }
            }
        }

        Ok(())
    })();

    if let Err(err) = result {
        if engine.call_active.load(Ordering::Acquire)
            && engine.call_generation.load(Ordering::Acquire) == generation
            && !engine.shutdown_flag.load(Ordering::Acquire)
        {
            engine.set_error(err);
        }
    }

    if should_uninit {
        unsafe {
            CoUninitialize();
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

        for _ in 0..5 {
            assert_eq!(vad.process_frame(&quiet), VadEvent::Silence);
        }

        assert_eq!(vad.process_frame(&speech), VadEvent::Silence);
        assert_eq!(vad.process_frame(&speech), VadEvent::Silence);
        match vad.process_frame(&speech) {
            VadEvent::SpeechStart { preroll } => {
                assert_eq!(preroll.len(), 8);
            }
            other => panic!("Expected SpeechStart, got {other:?}"),
        }
        assert!(vad.is_speaking());

        let mut ended = false;
        for _ in 0..20 {
            if let VadEvent::SpeechEnd { escaped_noise } = vad.process_frame(&quiet) {
                assert!(!escaped_noise);
                ended = true;
                break;
            }
        }
        assert!(ended, "Expected SpeechEnd after hangover");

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
        assert_eq!(early.observe_frame(-25.0, -55.0, 480), EarlyDecision::Wait);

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

        let speech = tone_frame(4000);
        for _ in 0..4 {
            engine.feed_pcm_frame(&speech);
        }
        assert!(physics.lock().unwrap().listening_rms() > 0.3);

        let quiet = tone_frame(2);
        for _ in 0..10 {
            engine.feed_pcm_frame(&quiet);
        }
        assert_eq!(mock_stt.call_count(), 1);
        assert_eq!(
            engine.state().partial_text(),
            Some("search youtube for rust")
        );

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

    #[test]
    fn continuous_live_voice_call_handles_multi_utterance_mute_stop_and_end() {
        let cfg = ConfigStore::new_in_memory(AetherConfig::default());
        let physics = PhysicsEngine::shared_with_mode(1920, 1080, OperatingMode::Skydive);
        let mock_stt = Arc::new(MockStt::new());
        mock_stt.push_transcript("open youtube");
        mock_stt.push_transcript("scroll down");
        mock_stt.push_transcript("stop");

        let emitted: Arc<Mutex<Vec<PromptSubmitRequest>>> = Arc::new(Mutex::new(Vec::new()));
        let emitted_cb = Arc::clone(&emitted);
        let seen_states: Arc<Mutex<Vec<VoiceState>>> = Arc::new(Mutex::new(Vec::new()));
        let states_cb = Arc::clone(&seen_states);

        let engine = VoiceEngine::with_stt(
            cfg,
            Arc::clone(&physics),
            mock_stt,
            Arc::new(move |req| {
                emitted_cb.lock().unwrap().push(req);
            }),
        );
        engine.set_state_callback(Arc::new(move |st| {
            states_cb.lock().unwrap().push(st);
        }));

        // Starts OFF on boot
        assert!(!engine.is_call_active());
        assert_eq!(engine.state(), VoiceState::Idle);

        // Start call
        engine.start_call();
        assert!(engine.is_call_active());
        assert!(engine.state().is_listening());

        let speech = tone_frame(4200);
        let quiet = tone_frame(2);

        // Utterance 1: "open youtube"
        for _ in 0..4 {
            engine.feed_call_pcm_frame(&speech);
        }
        for _ in 0..20 {
            engine.feed_call_pcm_frame(&quiet);
        }
        assert!(engine.is_call_active());
        assert!(engine.state().is_listening());

        // Mute silences RMS and blocks incoming frames
        engine.set_muted(true);
        assert!(engine.is_muted());
        assert_eq!(engine.state(), VoiceState::Muted);
        for _ in 0..6 {
            engine.feed_call_pcm_frame(&speech);
        }
        assert_eq!(physics.lock().unwrap().listening_rms(), 0.0);

        // Unmute and deliver utterance 2: "scroll down"
        engine.set_muted(false);
        assert!(!engine.is_muted());
        for _ in 0..4 {
            engine.feed_call_pcm_frame(&speech);
        }
        for _ in 0..20 {
            engine.feed_call_pcm_frame(&quiet);
        }
        assert!(engine.is_call_active());
        assert!(engine.state().is_listening());

        // Mid-speech speculative "stop" triggers immediately without waiting for full hangover
        for _ in 0..4 {
            engine.feed_call_pcm_frame(&speech);
        }
        for _ in 0..10 {
            engine.feed_call_pcm_frame(&quiet);
        }

        let captured = emitted.lock().unwrap();
        let texts: Vec<&str> = captured.iter().map(|r| r.text.as_str()).collect();
        assert_eq!(texts, vec!["open youtube", "scroll down", "stop"]);
        assert!(captured.iter().all(|r| r.from_voice));
        drop(captured);

        // End call cleanly returns to Idle & zeros RMS
        engine.end_call();
        assert!(!engine.is_call_active());
        assert_eq!(engine.state(), VoiceState::Idle);
        assert_eq!(physics.lock().unwrap().listening_rms(), 0.0);
        assert!(!seen_states.lock().unwrap().is_empty());
    }
}
