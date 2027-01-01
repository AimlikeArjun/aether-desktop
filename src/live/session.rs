//! Continuous Skydive Live Stream Orchestrator (`LiveStreamEngine`) for Aether v6.0.
//!
//! Replaces the old turn-based screenshot-by-screenshot loop with **3 concurrent real-time tasks**:
//! 1. **Live Video Feeder**: Continuously captures desktop frames (persistent DXGI/WGC + WIC JPEG
//!    with password-manager blackout) and streams changed frames immediately via `realtimeInput.video`.
//! 2. **Live Audio Feeder**: Streams 16 kHz PCM16 microphone audio in 30 ms frames continuously,
//!    feeding live perceptual RMS into the Liquid Glass Voice Pill and handling instant local
//!    stop words (`stop`, `cancel`, `ruk jao`) and spoken review approvals (`yes`/`no`).
//! 3. **Live Action & Barge-In Loop**: Receives streaming `ActionCall`s, voice responses (`AudioSpeaker`),
//!    and `Interrupted` barge-in signals, executing actions on Windows with zero screenshot pauses,
//!    yielding immediately whenever the user moves their physical mouse (`KillSwitch::is_user_yielded()`),
//!    and halting in `<1ms` on `Esc × 2`.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;

use crate::config::ConfigStore;
use crate::live::executor::SkydiveExecutor;
use crate::live::gemini::run_gemini_live_transport;
use crate::live::openai::run_openai_realtime_transport;
use crate::live::protocol::{LiveInbound, LiveOutbound};
use crate::memory::SessionMemory;
use crate::physics::SharedPhysics;
use crate::platform::{
    capture_screen_frame, DesktopObserver, GlassEngineHandle, KillSwitch, PhysicalInputArbiter,
    DEFAULT_JPEG_QUALITY,
};
use crate::protocol::{LiveProvider, LiveSessionSnapshot, LiveStreamState, VoiceState};
use crate::safety::{parse_voice_review_decision, ReviewGate};
use crate::voice::mic::open_default_mic;
use crate::voice::speaker::AudioSpeaker;

/// Maximum desktop JPEG width streamed over the live video feed (`1024px` balances crisp UI text
/// with ultra-low frame encoding & network latency).
const LIVE_VIDEO_MAX_WIDTH: u32 = 1024;

/// JPEG quality for continuous desktop video streaming (`62` keeps frames ~28–45 KB for fast streaming).
const LIVE_VIDEO_JPEG_QUALITY: u8 = 62;

/// Minimum idle heartbeat interval between static desktop frames so the model always stays fresh.
const IDLE_FRAME_HEARTBEAT_MS: u64 = 3500;

/// Compute a fast FNV-1a 64-bit hash over a strided sample of JPEG bytes to detect screen changes
/// in microseconds without decoding pixels.
fn quick_frame_fingerprint(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let step = (bytes.len() / 256).max(1);
    let mut i = 0;
    while i < bytes.len() {
        hash ^= bytes[i] as u64;
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        i += step;
    }
    hash ^ (bytes.len() as u64)
}

/// Thread-safe handle to Aether v6.0's continuous Skydive Live Stream Engine.
#[derive(Clone)]
pub struct LiveStreamEngine {
    config: ConfigStore,
    physics: SharedPhysics,
    arbiter: PhysicalInputArbiter,
    observer: DesktopObserver,
    memory: SessionMemory,
    kill_switch: Arc<KillSwitch>,
    glass: GlassEngineHandle,
    review_gate: ReviewGate,
    speaker: AudioSpeaker,
    snapshot: Arc<Mutex<LiveSessionSnapshot>>,
    outbound_tx: Arc<Mutex<Option<mpsc::Sender<LiveOutbound>>>>,
    stop_tx: Arc<Mutex<Option<watch::Sender<bool>>>>,
    mic_muted: Arc<AtomicBool>,
    task_handle: Arc<Mutex<Option<JoinHandle<()>>>>,
}

impl LiveStreamEngine {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        config: ConfigStore,
        physics: SharedPhysics,
        arbiter: PhysicalInputArbiter,
        observer: DesktopObserver,
        memory: SessionMemory,
        kill_switch: Arc<KillSwitch>,
        glass: GlassEngineHandle,
    ) -> Self {
        let initial_provider = config.live_provider();
        let initial_model = config.resolved_live_model(initial_provider);
        let initial_fps = config.live_fps();

        let snap = LiveSessionSnapshot {
            state: LiveStreamState::Idle,
            provider: initial_provider,
            model: initial_model,
            target_fps: initial_fps,
            ..Default::default()
        };

        Self {
            config,
            physics,
            arbiter,
            observer,
            memory,
            kill_switch,
            glass,
            review_gate: ReviewGate::new(),
            speaker: AudioSpeaker::new(),
            snapshot: Arc::new(Mutex::new(snap)),
            outbound_tx: Arc::new(Mutex::new(None)),
            stop_tx: Arc::new(Mutex::new(None)),
            mic_muted: Arc::new(AtomicBool::new(false)),
            task_handle: Arc::new(Mutex::new(None)),
        }
    }

    /// Return a live telemetry snapshot of the continuous streaming session.
    pub fn snapshot(&self) -> LiveSessionSnapshot {
        let mut snap = self
            .snapshot
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        snap.mic_muted = self.mic_muted.load(Ordering::Acquire);
        snap.user_yielded = self.kill_switch.is_user_yielded();
        snap.pending_review = self.review_gate.pending_snapshot();
        snap
    }

    /// True if a continuous live streaming session is currently active.
    pub fn is_active(&self) -> bool {
        matches!(
            self.snapshot().state,
            LiveStreamState::Connecting
                | LiveStreamState::Streaming
                | LiveStreamState::Acting
                | LiveStreamState::AwaitingReview
                | LiveStreamState::YieldedToUser
        )
    }

    /// Toggle microphone mute while keeping the live desktop video stream running.
    pub fn toggle_mute(&self) -> bool {
        let muted = !self.mic_muted.load(Ordering::Acquire);
        self.mic_muted.store(muted, Ordering::Release);
        {
            let mut snap = self.snapshot.lock().unwrap_or_else(|e| e.into_inner());
            snap.mic_muted = muted;
        }
        if muted {
            self.glass.set_voice_state(VoiceState::Muted);
        } else if self.is_active() {
            self.glass.set_voice_state(VoiceState::Listening {
                rms: 0.0,
                partial_text: "Live Stream".to_string(),
            });
        }
        self.glass.wake();
        muted
    }

    /// Send a mid-task text instruction directly into the active live stream (barge-in redirection).
    pub fn send_text(&self, text: impl Into<String>) -> Result<(), String> {
        let trimmed = text.into().trim().to_string();
        if trimmed.is_empty() {
            return Err("Text instruction cannot be empty".to_string());
        }

        // If a sensitive-action review is pending, check if this text approves/denies it!
        if self.review_gate.pending_snapshot().is_some() {
            if let Some(approved) = parse_voice_review_decision(&trimmed) {
                self.review_gate.resolve(None, approved);
                return Ok(());
            }
        }

        // Clear user-yield flag when user explicitly gives a new instruction.
        self.kill_switch.clear_user_yield();
        {
            let mut snap = self.snapshot.lock().unwrap_or_else(|e| e.into_inner());
            snap.user_yielded = false;
            snap.last_user_transcript = Some(trimmed.clone());
            if snap.state == LiveStreamState::YieldedToUser {
                snap.state = LiveStreamState::Streaming;
            }
        }

        let tx_opt = self
            .outbound_tx
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some(tx) = tx_opt {
            tx.try_send(LiveOutbound::TextInput(trimmed))
                .map_err(|e| format!("Failed sending text to live stream: {e}"))?;
            Ok(())
        } else {
            Err("Live stream is not active".to_string())
        }
    }

    /// Approve or deny a pending sensitive action review.
    pub fn resolve_review(&self, review_id: Option<&str>, approved: bool) -> bool {
        self.review_gate.resolve(review_id, approved)
    }

    /// Notify the live model immediately that the user moved their physical mouse and took control.
    pub fn notify_user_yield(&self) {
        self.review_gate.cancel_pending();
        self.speaker.flush();
        {
            let mut snap = self.snapshot.lock().unwrap_or_else(|e| e.into_inner());
            snap.user_yielded = true;
            if matches!(
                snap.state,
                LiveStreamState::Streaming | LiveStreamState::Acting | LiveStreamState::AwaitingReview
            ) {
                snap.state = LiveStreamState::YieldedToUser;
            }
        }
        if let Some(tx) = self
            .outbound_tx
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
        {
            let _ = tx.try_send(LiveOutbound::TextInput(
                "[SYSTEM] User moved their physical mouse and took manual control. Pause all desktop actions until the user gives a new voice or text instruction."
                    .to_string(),
            ));
        }
        self.glass.set_status_toast("Paused — You Have Control", 2200);
        self.glass.wake();
    }

    /// Start a continuous Skydive Live Stream session (video feed + audio stream + real-time actions).
    pub fn start(
        &self,
        provider_override: Option<LiveProvider>,
        model_override: Option<String>,
        initial_prompt: Option<String>,
    ) -> Result<LiveSessionSnapshot, String> {
        // Stop any existing session cleanly first
        self.stop();

        let provider = provider_override.unwrap_or_else(|| self.config.live_provider());
        if provider == LiveProvider::AntigravityMcp {
            return Err(
                "Active provider is Antigravity MCP (turn-based fallback). Set GEMINI_API_KEY (Free Tier) and switch provider to 'gemini_live' for continuous live video + voice streaming."
                    .to_string(),
            );
        }

        let api_key = match provider {
            LiveProvider::GeminiLive => self.config.resolved_gemini_api_key().ok_or_else(|| {
                "Missing GEMINI_API_KEY. Get a free Gemini API key at https://aistudio.google.com/apikey and set GEMINI_API_KEY (or add gemini_api_key in %APPDATA%\\Aether\\config.json)."
                    .to_string()
            })?,
            LiveProvider::OpenAiRealtime => self.config.resolved_openai_api_key().ok_or_else(|| {
                "Missing OPENAI_API_KEY. Set OPENAI_API_KEY (or add openai_api_key in %APPDATA%\\Aether\\config.json)."
                    .to_string()
            })?,
            LiveProvider::AntigravityMcp => unreachable!(),
        };

        let model = model_override
            .filter(|m| !m.trim().is_empty())
            .unwrap_or_else(|| self.config.resolved_live_model(provider));
        let target_fps = self.config.live_fps();

        self.kill_switch.reset_for_run();
        self.kill_switch.clear_user_yield();
        self.mic_muted.store(false, Ordering::Release);

        let (outbound_tx, outbound_rx) = mpsc::channel::<LiveOutbound>(128);
        let (inbound_tx, mut inbound_rx) = mpsc::channel::<LiveInbound>(128);
        let (stop_tx, stop_rx) = watch::channel(false);

        {
            *self.outbound_tx.lock().unwrap_or_else(|e| e.into_inner()) = Some(outbound_tx.clone());
            *self.stop_tx.lock().unwrap_or_else(|e| e.into_inner()) = Some(stop_tx.clone());
            let mut snap = self.snapshot.lock().unwrap_or_else(|e| e.into_inner());
            *snap = LiveSessionSnapshot {
                state: LiveStreamState::Connecting,
                provider,
                model: model.clone(),
                target_fps,
                frames_sent: 0,
                audio_chunks_sent: 0,
                actions_executed: 0,
                mic_muted: false,
                user_yielded: false,
                last_user_transcript: initial_prompt.clone(),
                last_model_transcript: None,
                last_action: None,
                pending_review: None,
                error: None,
            };
        }

        self.glass.set_voice_state(VoiceState::Listening {
            rms: 0.0,
            partial_text: format!("Connecting {}…", provider.display_name()),
        });
        self.glass.wake();

        let (screen_w, screen_h, _) = self.arbiter.screen_metrics();
        let engine = self.clone();

        let handle = tokio::spawn(async move {
            // 1. Spawn the bidirectional WebSocket transport (Gemini Live 1 or OpenAI Realtime)
            let transport_task = tokio::spawn(async move {
                match provider {
                    LiveProvider::GeminiLive => {
                        run_gemini_live_transport(
                            api_key,
                            model,
                            screen_w,
                            screen_h,
                            outbound_rx,
                            inbound_tx,
                        )
                        .await
                    }
                    LiveProvider::OpenAiRealtime => {
                        run_openai_realtime_transport(
                            api_key,
                            model,
                            screen_w,
                            screen_h,
                            outbound_rx,
                            inbound_tx,
                        )
                        .await
                    }
                    LiveProvider::AntigravityMcp => Ok(()),
                }
            });

            // 2. Spawn continuous Desktop Video Feeder (DXGI/WGC + WIC JPEG + ChangeGate)
            let video_out = outbound_tx.clone();
            let mut video_stop = stop_rx.clone();
            let video_snap = Arc::clone(&engine.snapshot);
            let video_task = tokio::spawn(async move {
                let frame_interval = Duration::from_millis((1000 / target_fps.max(1) as u64).max(66));
                let mut last_hash: u64 = 0;
                let mut last_sent = Instant::now() - Duration::from_secs(10);

                loop {
                    if *video_stop.borrow() {
                        break;
                    }
                    let cap = tokio::task::spawn_blocking(|| {
                        capture_screen_frame(
                            Some(LIVE_VIDEO_MAX_WIDTH),
                            Some(LIVE_VIDEO_JPEG_QUALITY.min(DEFAULT_JPEG_QUALITY)),
                        )
                    })
                    .await;

                    if let Ok(Ok(frame)) = cap {
                        let fp = quick_frame_fingerprint(&frame.jpeg_bytes);
                        let changed = fp != last_hash;
                        let heartbeat_due =
                            last_sent.elapsed() >= Duration::from_millis(IDLE_FRAME_HEARTBEAT_MS);

                        if changed || heartbeat_due {
                            last_hash = fp;
                            last_sent = Instant::now();
                            if video_out
                                .try_send(LiveOutbound::VideoFrameJpeg(frame.jpeg_bytes))
                                .is_ok()
                            {
                                let mut s = video_snap.lock().unwrap_or_else(|e| e.into_inner());
                                s.frames_sent = s.frames_sent.saturating_add(1);
                            }
                        }
                    }

                    tokio::select! {
                        _ = tokio::time::sleep(frame_interval) => {}
                        _ = video_stop.changed() => {
                            if *video_stop.borrow() {
                                break;
                            }
                        }
                    }
                }
            });

            // 3. Spawn continuous 16 kHz PCM16 Live Audio Feeder (Win32 waveInOpen)
            let audio_out = outbound_tx.clone();
            let audio_stop = stop_rx.clone();
            let audio_muted = Arc::clone(&engine.mic_muted);
            let audio_physics = Arc::clone(&engine.physics);
            let audio_glass = engine.glass.clone();
            let audio_snap = Arc::clone(&engine.snapshot);
            let audio_thread = std::thread::Builder::new()
                .name("aether-live-mic".to_string())
                .spawn(move || {
                    let Ok(mut mic) = open_default_mic() else {
                        tracing::warn!("Live mic open failed; continuing with video + text only");
                        return;
                    };
                    while !*audio_stop.borrow() {
                        let Some(frame) = mic.next_frame() else {
                            break;
                        };
                        if audio_muted.load(Ordering::Acquire) {
                            let mut eng = audio_physics.lock().unwrap_or_else(|e| e.into_inner());
                            eng.set_listening_rms(0.0);
                            continue;
                        }
                        {
                            let mut eng = audio_physics.lock().unwrap_or_else(|e| e.into_inner());
                            eng.set_listening_rms(frame.level);
                        }
                        audio_glass.wake();

                        let mut pcm_bytes = Vec::with_capacity(frame.samples.len() * 2);
                        for s in &frame.samples {
                            pcm_bytes.extend_from_slice(&s.to_le_bytes());
                        }
                        if audio_out.try_send(LiveOutbound::AudioPcm16k(pcm_bytes)).is_ok() {
                            let mut s = audio_snap.lock().unwrap_or_else(|e| e.into_inner());
                            s.audio_chunks_sent = s.audio_chunks_sent.saturating_add(1);
                        }
                    }
                    mic.stop();
                })
                .ok();

            // 4. Main Real-Time Inbound Event & Skydive Action Executor Loop
            let executor = SkydiveExecutor {
                config: engine.config.clone(),
                physics: Arc::clone(&engine.physics),
                arbiter: engine.arbiter.clone(),
                observer: engine.observer.clone(),
                memory: engine.memory.clone(),
                kill_switch: Arc::clone(&engine.kill_switch),
                glass: engine.glass.clone(),
                review_gate: engine.review_gate.clone(),
            };

            let mut ready_sent_initial = false;
            let mut loop_stop = stop_rx.clone();

            loop {
                tokio::select! {
                    _ = loop_stop.changed() => {
                        if *loop_stop.borrow() {
                            break;
                        }
                    }
                    maybe_ev = inbound_rx.recv() => {
                        let Some(ev) = maybe_ev else {
                            break;
                        };
                        match ev {
                            LiveInbound::Ready => {
                                {
                                    let mut s = engine.snapshot.lock().unwrap_or_else(|e| e.into_inner());
                                    s.state = LiveStreamState::Streaming;
                                    s.error = None;
                                }
                                engine.glass.set_voice_state(VoiceState::Listening {
                                    rms: 0.0,
                                    partial_text: "Live — Speak anytime".to_string(),
                                });
                                engine.glass.wake();

                                if !ready_sent_initial {
                                    ready_sent_initial = true;
                                    if let Some(ref prompt) = initial_prompt {
                                        if !prompt.trim().is_empty() {
                                            let _ = outbound_tx.try_send(LiveOutbound::TextInput(prompt.clone()));
                                        }
                                    }
                                }
                            }
                            LiveInbound::AudioPcm24k(pcm) => {
                                engine.speaker.push_pcm24k(pcm);
                            }
                            LiveInbound::Interrupted => {
                                // User spoke mid-task: immediately flush audio playback for instant barge-in!
                                engine.speaker.flush();
                                engine.kill_switch.clear_user_yield();
                                {
                                    let mut s = engine.snapshot.lock().unwrap_or_else(|e| e.into_inner());
                                    s.user_yielded = false;
                                    s.state = LiveStreamState::Streaming;
                                }
                            }
                            LiveInbound::UserTranscript { text, is_final } => {
                                // Check for instant spoken stop or review decision!
                                if engine.review_gate.pending_snapshot().is_some() {
                                    if let Some(approved) = parse_voice_review_decision(&text) {
                                        engine.review_gate.resolve(None, approved);
                                    }
                                }
                                if crate::instant::is_stop_command(&text) {
                                    engine.kill_switch.trip();
                                    let _ = stop_tx.send(true);
                                    break;
                                }
                                {
                                    let mut s = engine.snapshot.lock().unwrap_or_else(|e| e.into_inner());
                                    s.last_user_transcript = Some(text.clone());
                                    if is_final && s.state == LiveStreamState::YieldedToUser {
                                        engine.kill_switch.clear_user_yield();
                                        s.user_yielded = false;
                                        s.state = LiveStreamState::Streaming;
                                    }
                                }
                                engine.glass.set_voice_state(VoiceState::Listening {
                                    rms: 0.35,
                                    partial_text: text,
                                });
                                engine.glass.wake();
                            }
                            LiveInbound::ModelTranscript { text, .. } => {
                                let mut s = engine.snapshot.lock().unwrap_or_else(|e| e.into_inner());
                                s.last_model_transcript = Some(text.clone());
                                drop(s);
                                engine.glass.set_voice_state(VoiceState::SpeakingFeedback { text });
                                engine.glass.wake();
                            }
                            LiveInbound::ActionCall { call_id, name, action } => {
                                let short = action.short_label();
                                {
                                    let mut s = engine.snapshot.lock().unwrap_or_else(|e| e.into_inner());
                                    s.state = LiveStreamState::Acting;
                                    s.last_action = Some(short.clone());
                                }
                                let snap_ref = Arc::clone(&engine.snapshot);
                                let on_review = move |awaiting: bool| {
                                    let mut s = snap_ref.lock().unwrap_or_else(|e| e.into_inner());
                                    s.state = if awaiting {
                                        LiveStreamState::AwaitingReview
                                    } else {
                                        LiveStreamState::Acting
                                    };
                                };
                                let result = executor.execute(&action, &on_review).await;
                                {
                                    let mut s = engine.snapshot.lock().unwrap_or_else(|e| e.into_inner());
                                    if result.ok {
                                        s.actions_executed = s.actions_executed.saturating_add(1);
                                    }
                                    s.state = if result.paused_for_user {
                                        LiveStreamState::YieldedToUser
                                    } else {
                                        LiveStreamState::Streaming
                                    };
                                }
                                let _ = outbound_tx
                                    .send(LiveOutbound::ToolResult {
                                        call_id,
                                        name,
                                        ok: result.ok,
                                        message: result.message,
                                    })
                                    .await;
                            }
                            LiveInbound::ActionCancelled { .. } => {
                                engine.review_gate.cancel_pending();
                            }
                            LiveInbound::TurnComplete => {
                                let mut s = engine.snapshot.lock().unwrap_or_else(|e| e.into_inner());
                                if s.state == LiveStreamState::Acting {
                                    s.state = LiveStreamState::Streaming;
                                }
                            }
                            LiveInbound::GoAway => {
                                engine.glass.set_status_toast("Live session renewing…", 2000);
                                break;
                            }
                            LiveInbound::Error(err) => {
                                tracing::warn!("Live stream error: {err}");
                                {
                                    let mut s = engine.snapshot.lock().unwrap_or_else(|e| e.into_inner());
                                    s.state = LiveStreamState::Error;
                                    s.error = Some(err.clone());
                                }
                                engine.glass.set_voice_state(VoiceState::Error(err));
                                engine.glass.wake();
                                break;
                            }
                        }
                    }
                }
            }

            // Clean teardown of all 3 streaming tasks
            let _ = stop_tx.send(true);
            let _ = outbound_tx.try_send(LiveOutbound::Shutdown);
            video_task.abort();
            transport_task.abort();
            engine.review_gate.cancel_pending();
            engine.speaker.flush();
            if let Some(t) = audio_thread {
                let _ = t.join();
            }
            {
                let mut eng = engine.physics.lock().unwrap_or_else(|e| e.into_inner());
                eng.set_listening_rms(0.0);
                eng.recall_all_to_dock();
            }
            {
                let mut s = engine.snapshot.lock().unwrap_or_else(|e| e.into_inner());
                if s.state != LiveStreamState::Error {
                    s.state = LiveStreamState::Idle;
                }
                s.pending_review = None;
            }
            if engine.snapshot().state == LiveStreamState::Idle {
                engine.glass.set_voice_state(VoiceState::Idle);
            }
            engine.glass.wake();
        });

        *self.task_handle.lock().unwrap_or_else(|e| e.into_inner()) = Some(handle);
        Ok(self.snapshot())
    }

    /// Immediately stop the continuous Live Stream session, flush audio, and cancel pending reviews.
    pub fn stop(&self) {
        self.review_gate.cancel_pending();
        self.speaker.flush();
        if let Some(tx) = self.stop_tx.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = tx.send(true);
        }
        if let Some(out) = self
            .outbound_tx
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            let _ = out.try_send(LiveOutbound::Shutdown);
        }
        if let Some(h) = self
            .task_handle
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            h.abort();
        }
        {
            let mut s = self.snapshot.lock().unwrap_or_else(|e| e.into_inner());
            s.state = LiveStreamState::Idle;
            s.pending_review = None;
        }
        self.glass.set_voice_state(VoiceState::Idle);
        self.glass.wake();
    }

    /// Cleanly shut down the live stream engine and audio speaker on app exit.
    pub fn shutdown(&self) {
        self.stop();
        self.speaker.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quick_frame_fingerprint_detects_changes() {
        let a = vec![1u8; 4096];
        let mut b = a.clone();
        b[1024] = 99;
        assert_ne!(quick_frame_fingerprint(&a), quick_frame_fingerprint(&b));
        assert_eq!(quick_frame_fingerprint(&a), quick_frame_fingerprint(&a));
    }
}
