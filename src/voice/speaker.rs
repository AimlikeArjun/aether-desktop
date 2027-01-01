//! Zero-dependency native Windows 24 kHz 16-bit mono PCM audio playback (`waveOutOpen`)
//! for real-time Gemini Live / OpenAI Realtime voice output with instant barge-in flush.
//!
//! Compiles cleanly on both Windows (`#[cfg(windows)]`) and Linux/macOS (`#[cfg(not(windows))]` mock).

use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

/// Output sample rate emitted by Gemini Live and OpenAI Realtime (`24 kHz`, mono PCM16 LE).
pub const OUTPUT_SAMPLE_RATE: u32 = 24_000;

enum SpeakerCmd {
    #[allow(dead_code)]
    Play(Vec<u8>),
    Flush,
    Stop,
}

/// Non-blocking real-time PCM16 24 kHz audio player with instant barge-in `flush()`.
#[derive(Clone)]
pub struct AudioSpeaker {
    tx: Arc<Mutex<Option<Sender<SpeakerCmd>>>>,
    _thread: Arc<Mutex<Option<JoinHandle<()>>>>,
}

impl std::fmt::Debug for AudioSpeaker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AudioSpeaker").finish()
    }
}

impl AudioSpeaker {
    /// Spawn the background audio playback thread (lazy-opens `waveOutOpen` on Windows).
    pub fn new() -> Self {
        let (tx, rx) = mpsc::channel::<SpeakerCmd>();
        let handle = std::thread::Builder::new()
            .name("aether-speaker-24k".to_string())
            .spawn(move || {
                #[cfg(windows)]
                win_speaker::run_speaker_loop(rx);

                #[cfg(not(windows))]
                {
                    while let Ok(cmd) = rx.recv() {
                        if matches!(cmd, SpeakerCmd::Stop) {
                            break;
                        }
                    }
                }
            })
            .ok();

        Self {
            tx: Arc::new(Mutex::new(Some(tx))),
            _thread: Arc::new(Mutex::new(handle)),
        }
    }

    /// Queue a raw 24 kHz 16-bit little-endian mono PCM chunk for playback.
    /// Discards tiny all-zero leading chunks (`<= 4` bytes).
    pub fn push_pcm24k(&self, bytes: Vec<u8>) {
        if bytes.len() <= 4 && bytes.iter().all(|&b| b == 0) {
            return;
        }
        if let Some(ref tx) = *self.tx.lock().unwrap_or_else(|e| e.into_inner()) {
            let _ = tx.send(SpeakerCmd::Play(bytes));
        }
    }

    /// Immediately flush queued audio playback (called on user barge-in / `Interrupted` / `Esc × 2`).
    pub fn flush(&self) {
        if let Some(ref tx) = *self.tx.lock().unwrap_or_else(|e| e.into_inner()) {
            let _ = tx.send(SpeakerCmd::Flush);
        }
    }

    /// Shut down the audio output device cleanly.
    pub fn shutdown(&self) {
        if let Some(tx) = self.tx.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = tx.send(SpeakerCmd::Stop);
        }
    }
}

impl Default for AudioSpeaker {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(windows)]
mod win_speaker {
    use std::collections::VecDeque;
    use std::mem::size_of;
    use std::ptr::null_mut;
    use std::sync::mpsc::Receiver;
    use std::time::Duration;

    use windows::Win32::Media::Audio::{
        waveOutClose, waveOutOpen, waveOutPrepareHeader, waveOutReset, waveOutUnprepareHeader,
        waveOutWrite, CALLBACK_NULL, HWAVEOUT, WAVEFORMATEX, WAVEHDR, WAVE_FORMAT_PCM,
        WAVE_MAPPER, WHDR_DONE,
    };
    use windows::Win32::Media::MMSYSERR_NOERROR;

    use super::{SpeakerCmd, OUTPUT_SAMPLE_RATE};

    struct QueuedBuffer {
        hdr: Box<WAVEHDR>,
        _data: Vec<u8>,
    }

    pub fn run_speaker_loop(rx: Receiver<SpeakerCmd>) {
        let mut hwo = HWAVEOUT(null_mut());
        let mut in_flight: VecDeque<QueuedBuffer> = VecDeque::new();

        let ensure_open = |hwo: &mut HWAVEOUT| -> bool {
            if !hwo.0.is_null() {
                return true;
            }
            let fmt = WAVEFORMATEX {
                wFormatTag: WAVE_FORMAT_PCM as u16,
                nChannels: 1,
                nSamplesPerSec: OUTPUT_SAMPLE_RATE,
                nAvgBytesPerSec: OUTPUT_SAMPLE_RATE * 2,
                nBlockAlign: 2,
                wBitsPerSample: 16,
                cbSize: 0,
            };
            let mm = unsafe {
                waveOutOpen(
                    Some(hwo),
                    WAVE_MAPPER,
                    &fmt,
                    0,
                    0,
                    CALLBACK_NULL,
                )
            };
            mm == MMSYSERR_NOERROR && !hwo.0.is_null()
        };

        let reclaim_done = |hwo: HWAVEOUT, in_flight: &mut VecDeque<QueuedBuffer>| {
            if hwo.0.is_null() {
                return;
            }
            while let Some(front) = in_flight.front_mut() {
                if (front.hdr.dwFlags & WHDR_DONE) != 0 {
                    unsafe {
                        let _ = waveOutUnprepareHeader(
                            hwo,
                            &mut *front.hdr as *mut WAVEHDR,
                            size_of::<WAVEHDR>() as u32,
                        );
                    }
                    in_flight.pop_front();
                } else {
                    break;
                }
            }
        };

        loop {
            match rx.recv_timeout(Duration::from_millis(40)) {
                Ok(SpeakerCmd::Play(mut data)) => {
                    if data.is_empty() || !ensure_open(&mut hwo) {
                        continue;
                    }
                    reclaim_done(hwo, &mut in_flight);
                    let mut hdr = Box::new(WAVEHDR {
                        lpData: windows::core::PSTR(data.as_mut_ptr()),
                        dwBufferLength: data.len() as u32,
                        dwBytesRecorded: 0,
                        dwUser: 0,
                        dwFlags: 0,
                        dwLoops: 0,
                        lpNext: null_mut(),
                        reserved: 0,
                    });
                    unsafe {
                        if waveOutPrepareHeader(
                            hwo,
                            &mut *hdr as *mut WAVEHDR,
                            size_of::<WAVEHDR>() as u32,
                        ) == MMSYSERR_NOERROR
                        {
                            if waveOutWrite(
                                hwo,
                                &mut *hdr as *mut WAVEHDR,
                                size_of::<WAVEHDR>() as u32,
                            ) == MMSYSERR_NOERROR
                            {
                                in_flight.push_back(QueuedBuffer { hdr, _data: data });
                            } else {
                                let _ = waveOutUnprepareHeader(
                                    hwo,
                                    &mut *hdr as *mut WAVEHDR,
                                    size_of::<WAVEHDR>() as u32,
                                );
                            }
                        }
                    }
                }
                Ok(SpeakerCmd::Flush) => {
                    if !hwo.0.is_null() {
                        unsafe {
                            let _ = waveOutReset(hwo);
                            for mut buf in in_flight.drain(..) {
                                let _ = waveOutUnprepareHeader(
                                    hwo,
                                    &mut *buf.hdr as *mut WAVEHDR,
                                    size_of::<WAVEHDR>() as u32,
                                );
                            }
                        }
                    }
                }
                Ok(SpeakerCmd::Stop) => break,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                    reclaim_done(hwo, &mut in_flight);
                }
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }

        if !hwo.0.is_null() {
            unsafe {
                let _ = waveOutReset(hwo);
                for mut buf in in_flight.drain(..) {
                    let _ = waveOutUnprepareHeader(
                        hwo,
                        &mut *buf.hdr as *mut WAVEHDR,
                        size_of::<WAVEHDR>() as u32,
                    );
                }
                let _ = waveOutClose(hwo);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn speaker_accepts_chunks_flushes_and_shuts_down_cleanly() {
        let speaker = AudioSpeaker::new();
        speaker.push_pcm24k(vec![0, 0, 0, 0]); // tiny zero chunk ignored
        speaker.push_pcm24k(vec![12, 34, 56, 78, 90, 12]);
        speaker.flush();
        speaker.shutdown();
    }
}
