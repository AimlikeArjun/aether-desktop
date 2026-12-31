//! Zero-dependency microphone capture (`16 kHz`, `16-bit signed PCM mono`, `30ms` frames)
//! and Freefall-compatible perceptual RMS level metering for Aether v4.0.
//!
//! Perceptual level formula adapted from `walidboulanouar/freefall` (`Audio.swift`, MIT License):
//! `db = 20.0 * (rms / 32768.0).max(1e-6).log10()`
//! `level = ((db + 50.0) / 50.0).clamp(0.0, 1.0)`

use std::collections::VecDeque;

/// Target audio capture sample rate in Hz.
pub const SAMPLE_RATE: u32 = 16_000;

/// Mono channel count.
pub const CHANNELS: u16 = 1;

/// Signed 16-bit linear PCM sample width.
pub const BITS_PER_SAMPLE: u16 = 16;

/// Nominal frame duration in milliseconds (`30ms`).
pub const FRAME_MS: u32 = 30;

/// Number of `i16` samples in one `30ms` frame at `16 kHz` (`480`).
pub const SAMPLES_PER_FRAME: usize = (SAMPLE_RATE as usize * FRAME_MS as usize) / 1000;

/// Byte length of one `30ms` PCM16 mono frame (`960` bytes).
pub const BYTES_PER_FRAME: usize = SAMPLES_PER_FRAME * 2;

/// Minimum dBFS floor mapped to perceptual level `0.0`.
pub const LEVEL_FLOOR_DB: f32 = -50.0;

/// Dynamic range in dB mapped onto `[0.0, 1.0]`.
pub const LEVEL_RANGE_DB: f32 = 50.0;

/// Compute raw root-mean-square amplitude over signed 16-bit PCM samples.
#[inline]
pub fn frame_rms(samples: &[i16]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let mut sum_sq = 0.0_f64;
    for &s in samples {
        let v = s as f64;
        sum_sq += v * v;
    }
    (sum_sq / samples.len() as f64).sqrt() as f32
}

/// Convert raw PCM16 RMS amplitude into decibels relative to full scale (`dBFS`).
#[inline]
pub fn rms_to_db(rms: f32) -> f32 {
    20.0 * (rms / 32768.0).max(1e-6).log10()
}

/// Convert `dBFS` into a normalized perceptual level in `0.0..=1.0` matching Freefall.
#[inline]
pub fn db_to_level(db: f32) -> f32 {
    if !db.is_finite() {
        return 0.0;
    }
    ((db - LEVEL_FLOOR_DB) / LEVEL_RANGE_DB).clamp(0.0, 1.0)
}

/// Compute `dBFS` directly from a slice of signed 16-bit PCM samples.
#[inline]
pub fn frame_db(samples: &[i16]) -> f32 {
    rms_to_db(frame_rms(samples))
}

/// Compute normalized perceptual RMS level (`0.0..=1.0`) directly from PCM16 samples.
#[inline]
pub fn frame_level(samples: &[i16]) -> f32 {
    db_to_level(frame_db(samples))
}

/// One captured `30ms` mono PCM16 audio frame with precomputed RMS metrics.
#[derive(Debug, Clone, PartialEq)]
pub struct AudioFrame {
    pub samples: Vec<i16>,
    pub rms: f32,
    pub db: f32,
    pub level: f32,
}

impl AudioFrame {
    /// Wrap raw PCM16 samples and compute `rms`, `db`, and perceptual `level`.
    pub fn from_pcm(samples: Vec<i16>) -> Self {
        let rms = frame_rms(&samples);
        let db = rms_to_db(rms);
        let level = db_to_level(db);
        Self {
            samples,
            rms,
            db,
            level,
        }
    }

    /// Decode little-endian PCM16 bytes into an [`AudioFrame`].
    pub fn from_le_bytes(bytes: &[u8]) -> Self {
        let mut samples = Vec::with_capacity(bytes.len() / 2);
        for chunk in bytes.chunks_exact(2) {
            samples.push(i16::from_le_bytes([chunk[0], chunk[1]]));
        }
        Self::from_pcm(samples)
    }
}

/// Encode signed 16-bit mono PCM samples into a standard 44-byte-header RIFF/WAVE buffer.
pub fn encode_wav_pcm16_mono(samples: &[i16], sample_rate: u32) -> Vec<u8> {
    let data_bytes = (samples.len() * 2) as u32;
    let byte_rate = sample_rate * 2;
    let riff_size = 36u32.saturating_add(data_bytes);

    let mut out = Vec::with_capacity(44 + samples.len() * 2);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&riff_size.to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16u32.to_le_bytes()); // PCM fmt chunk size
    out.extend_from_slice(&1u16.to_le_bytes()); // AudioFormat = PCM
    out.extend_from_slice(&1u16.to_le_bytes()); // NumChannels = 1
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&byte_rate.to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes()); // BlockAlign = 2 bytes
    out.extend_from_slice(&16u16.to_le_bytes()); // BitsPerSample = 16
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_bytes.to_le_bytes());
    for &sample in samples {
        out.extend_from_slice(&sample.to_le_bytes());
    }
    out
}

/// Abstract frame source emitting `30ms` mono PCM16 frames.
pub trait MicCapture: Send {
    /// Block briefly until the next `30ms` frame is ready, or return `None` when stopped.
    fn next_frame(&mut self) -> Option<AudioFrame>;

    /// Stop capturing and release the underlying audio device.
    fn stop(&mut self);
}

// ---------------------------------------------------------------------------
// Windows Native Win32 `waveInOpen` Capture (0 extra crates, 0 DLLs)
// ---------------------------------------------------------------------------

#[cfg(windows)]
mod win_mic {
    use std::mem::size_of;
    use std::ptr::null_mut;

    use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
    use windows::Win32::Media::Audio::{
        waveInAddBuffer, waveInClose, waveInOpen, waveInPrepareHeader, waveInReset, waveInStart,
        waveInStop, waveInUnprepareHeader, CALLBACK_EVENT, HWAVEIN, WAVEFORMATEX, WAVEHDR,
        WAVE_FORMAT_PCM, WAVE_MAPPER,
    };
    use windows::Win32::Media::MMSYSERR_NOERROR;
    use windows::Win32::System::Threading::{CreateEventW, SetEvent, WaitForSingleObject};

    use super::{AudioFrame, MicCapture, BITS_PER_SAMPLE, BYTES_PER_FRAME, CHANNELS, SAMPLE_RATE};

    const BUFFER_COUNT: usize = 4;

    pub struct WinWaveInMic {
        hwi: HWAVEIN,
        event: HANDLE,
        headers: Vec<Box<WAVEHDR>>,
        buffers: Vec<Box<[u8; BYTES_PER_FRAME]>>,
        next_idx: usize,
        stopped: bool,
    }

    // `HWAVEIN` and `HANDLE` are OS kernel handles safe to move between threads.
    unsafe impl Send for WinWaveInMic {}

    impl WinWaveInMic {
        pub fn open() -> Result<Self, String> {
            let format = WAVEFORMATEX {
                wFormatTag: WAVE_FORMAT_PCM as u16,
                nChannels: CHANNELS,
                nSamplesPerSec: SAMPLE_RATE,
                nAvgBytesPerSec: SAMPLE_RATE * (CHANNELS as u32) * (BITS_PER_SAMPLE as u32 / 8),
                nBlockAlign: CHANNELS * (BITS_PER_SAMPLE / 8),
                wBitsPerSample: BITS_PER_SAMPLE,
                cbSize: 0,
            };

            let event = unsafe { CreateEventW(None, false, false, None) }
                .map_err(|e| format!("CreateEventW failed for waveIn: {e}"))?;

            let mut hwi = HWAVEIN(null_mut());
            let mm = unsafe {
                waveInOpen(
                    Some(&mut hwi),
                    WAVE_MAPPER,
                    &format,
                    event.0 as usize,
                    0,
                    CALLBACK_EVENT,
                )
            };
            if mm != MMSYSERR_NOERROR || hwi.0.is_null() {
                unsafe {
                    let _ = CloseHandle(event);
                }
                return Err(format!("waveInOpen failed with MMRESULT={mm}"));
            }

            let mut headers = Vec::<Box<WAVEHDR>>::with_capacity(BUFFER_COUNT);
            let mut buffers = Vec::with_capacity(BUFFER_COUNT);

            for _ in 0..BUFFER_COUNT {
                let mut buf = Box::new([0u8; BYTES_PER_FRAME]);
                let mut hdr = Box::new(WAVEHDR {
                    lpData: windows::core::PSTR(buf.as_mut_ptr()),
                    dwBufferLength: BYTES_PER_FRAME as u32,
                    dwBytesRecorded: 0,
                    dwUser: 0,
                    dwFlags: 0,
                    dwLoops: 0,
                    lpNext: null_mut(),
                    reserved: 0,
                });

                let prep = unsafe {
                    waveInPrepareHeader(hwi, &mut *hdr as *mut WAVEHDR, size_of::<WAVEHDR>() as u32)
                };
                if prep != MMSYSERR_NOERROR {
                    unsafe {
                        let _ = waveInReset(hwi);
                        for prev in &mut headers {
                            let _ = waveInUnprepareHeader(
                                hwi,
                                &mut **prev as *mut WAVEHDR,
                                size_of::<WAVEHDR>() as u32,
                            );
                        }
                        let _ = waveInClose(hwi);
                        let _ = CloseHandle(event);
                    }
                    return Err(format!("waveInPrepareHeader failed with MMRESULT={prep}"));
                }

                let add = unsafe {
                    waveInAddBuffer(hwi, &mut *hdr as *mut WAVEHDR, size_of::<WAVEHDR>() as u32)
                };
                if add != MMSYSERR_NOERROR {
                    unsafe {
                        let _ = waveInReset(hwi);
                        let _ = waveInUnprepareHeader(
                            hwi,
                            &mut *hdr as *mut WAVEHDR,
                            size_of::<WAVEHDR>() as u32,
                        );
                        for prev in &mut headers {
                            let _ = waveInUnprepareHeader(
                                hwi,
                                &mut **prev as *mut WAVEHDR,
                                size_of::<WAVEHDR>() as u32,
                            );
                        }
                        let _ = waveInClose(hwi);
                        let _ = CloseHandle(event);
                    }
                    return Err(format!("waveInAddBuffer failed with MMRESULT={add}"));
                }

                buffers.push(buf);
                headers.push(hdr);
            }

            let start = unsafe { waveInStart(hwi) };
            if start != MMSYSERR_NOERROR {
                unsafe {
                    let _ = waveInReset(hwi);
                    for hdr in &mut headers {
                        let _ = waveInUnprepareHeader(
                            hwi,
                            &mut **hdr as *mut WAVEHDR,
                            size_of::<WAVEHDR>() as u32,
                        );
                    }
                    let _ = waveInClose(hwi);
                    let _ = CloseHandle(event);
                }
                return Err(format!("waveInStart failed with MMRESULT={start}"));
            }

            Ok(Self {
                hwi,
                event,
                headers,
                buffers,
                next_idx: 0,
                stopped: false,
            })
        }
    }

    impl MicCapture for WinWaveInMic {
        fn next_frame(&mut self) -> Option<AudioFrame> {
            while !self.stopped {
                let idx = self.next_idx;
                let hdr = &mut *self.headers[idx];
                const WHDR_DONE_FLAG: u32 = 1;
                if (hdr.dwFlags & WHDR_DONE_FLAG) != 0 {
                    let n = (hdr.dwBytesRecorded as usize).min(BYTES_PER_FRAME);
                    let frame = AudioFrame::from_le_bytes(&self.buffers[idx][..n]);

                    hdr.dwBytesRecorded = 0;
                    hdr.dwFlags &= !WHDR_DONE_FLAG;
                    let _ = unsafe {
                        waveInAddBuffer(self.hwi, hdr as *mut WAVEHDR, size_of::<WAVEHDR>() as u32)
                    };
                    self.next_idx = (idx + 1) % self.headers.len();
                    return Some(frame);
                }

                let wait = unsafe { WaitForSingleObject(self.event, 80) };
                if wait != WAIT_OBJECT_0 && self.stopped {
                    return None;
                }
            }
            None
        }

        fn stop(&mut self) {
            if self.stopped {
                return;
            }
            self.stopped = true;
            unsafe {
                let _ = waveInStop(self.hwi);
                let _ = waveInReset(self.hwi);
                let _ = SetEvent(self.event);
            }
        }
    }

    impl Drop for WinWaveInMic {
        fn drop(&mut self) {
            self.stop();
            unsafe {
                for hdr in &mut self.headers {
                    let _ = waveInUnprepareHeader(
                        self.hwi,
                        &mut **hdr as *mut WAVEHDR,
                        size_of::<WAVEHDR>() as u32,
                    );
                }
                let _ = waveInClose(self.hwi);
                let _ = CloseHandle(self.event);
            }
        }
    }
}

#[cfg(windows)]
pub use win_mic::WinWaveInMic;

// ---------------------------------------------------------------------------
// Deterministic Non-Windows Mock Emitter (for Linux unit tests)
// ---------------------------------------------------------------------------

/// Deterministic frame queue implementing [`MicCapture`] for cross-platform tests.
#[derive(Debug, Default)]
pub struct MockMicCapture {
    frames: VecDeque<AudioFrame>,
    stopped: bool,
}

impl MockMicCapture {
    pub fn new(frames: Vec<AudioFrame>) -> Self {
        Self {
            frames: VecDeque::from(frames),
            stopped: false,
        }
    }

    pub fn push_frame(&mut self, frame: AudioFrame) {
        self.frames.push_back(frame);
    }

    pub fn push_pcm(&mut self, samples: Vec<i16>) {
        self.frames.push_back(AudioFrame::from_pcm(samples));
    }
}

impl MicCapture for MockMicCapture {
    fn next_frame(&mut self) -> Option<AudioFrame> {
        if self.stopped {
            return None;
        }
        self.frames.pop_front()
    }

    fn stop(&mut self) {
        self.stopped = true;
        self.frames.clear();
    }
}

/// Open the default OS microphone (Win32 `waveInOpen` on Windows, empty mock on non-Windows).
pub fn open_default_mic() -> Result<Box<dyn MicCapture>, String> {
    #[cfg(windows)]
    {
        Ok(Box::new(WinWaveInMic::open()?))
    }
    #[cfg(not(windows))]
    {
        Ok(Box::new(MockMicCapture::default()))
    }
}
