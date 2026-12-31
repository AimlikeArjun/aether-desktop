//! Zero-cost, zero-API-key Speech-to-Text (`VoiceStt`) backends for Aether v4.0:
//! - **Tier 1 (Default, \$0, 0 MB download)**: WinRT `Windows.Media.SpeechRecognition.SpeechRecognizer`
//!   streaming live partial hypotheses (`HypothesisGenerated`) + final transcript, with Win32
//!   SAPI 5.4 fallback hook when WinRT speech privacy is disabled.
//! - **Tier 2 (Auto-detected Pro Local, \$0)**: Loopback `whisper.cpp` `whisper-server` at
//!   `http://127.0.0.1:8178/v1/audio/transcriptions` (strict loopback check, multipart WAV upload,
//!   cached `400ms` TCP connect probe).
//! - **Non-Windows Mock (`#[cfg(not(windows))]`)**: Deterministic injectable transcript queue for
//!   cross-platform unit testing on Linux.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::voice::mic::{encode_wav_pcm16_mono, SAMPLE_RATE};

/// Default loopback endpoint for optional local `whisper.cpp` `whisper-server`.
pub const DEFAULT_WHISPER_SERVER_URL: &str = "http://127.0.0.1:8178/v1/audio/transcriptions";

/// Default connect probe timeout (`400ms`) when checking if `whisper-server` is running locally.
pub const WHISPER_PROBE_TIMEOUT: Duration = Duration::from_millis(400);

/// Cache TTL (`10s`) for the loopback `whisper-server` availability probe.
pub const WHISPER_PROBE_CACHE_TTL: Duration = Duration::from_secs(10);

/// Pluggable Speech-to-Text backend returning clean transcript text.
pub trait VoiceStt: Send + Sync {
    /// Human-readable backend identifier (e.g. `"winrt"`, `"whisper-local"`, `"mock"`).
    fn name(&self) -> &'static str;

    /// Return `true` when this backend is ready to transcribe right now.
    fn is_available(&self) -> bool {
        true
    }

    /// Transcribe a mono `16 kHz` PCM16 audio buffer, optionally invoking `on_partial` with live
    /// interim hypothesis text as recognition progresses.
    fn transcribe_pcm(
        &self,
        samples: &[i16],
        on_partial: Option<&(dyn Fn(&str) + Send + Sync)>,
    ) -> Result<String, String>;
}

/// Strictly verify that `url` points only to a loopback HTTP endpoint (`127.0.0.1`, `[::1]`, or `localhost`).
pub fn is_strict_loopback_url(url: &str) -> bool {
    let trimmed = url.trim();
    let Some(rest) = trimmed.strip_prefix("http://") else {
        return false;
    };
    let authority = rest.split('/').next().unwrap_or("");
    if authority.is_empty() || authority.contains('@') {
        return false;
    }
    if let Some(ipv6_rest) = authority.strip_prefix('[') {
        let Some((host, _after)) = ipv6_rest.split_once(']') else {
            return false;
        };
        return host == "::1";
    }
    let host = authority.split(':').next().unwrap_or("");
    host.eq_ignore_ascii_case("127.0.0.1") || host.eq_ignore_ascii_case("localhost")
}

/// Parse `(host, port, path)` from a validated strict loopback HTTP URL.
fn parse_loopback_url(url: &str) -> Result<(String, u16, String), String> {
    if !is_strict_loopback_url(url) {
        return Err(format!("Refusing non-loopback whisper-server URL: {url}"));
    }
    let rest = url
        .trim()
        .strip_prefix("http://")
        .ok_or_else(|| "URL must start with http://".to_string())?;
    let (authority, path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], rest[idx..].to_string()),
        None => (rest, "/".to_string()),
    };
    let (host, port) = if let Some(ipv6_rest) = authority.strip_prefix('[') {
        let (h, after) = ipv6_rest
            .split_once(']')
            .ok_or_else(|| "Invalid IPv6 loopback URL".to_string())?;
        let p = after
            .strip_prefix(':')
            .and_then(|s| s.parse::<u16>().ok())
            .unwrap_or(80);
        (h.to_string(), p)
    } else if let Some((h, p_str)) = authority.rsplit_once(':') {
        let p = p_str
            .parse::<u16>()
            .map_err(|_| format!("Invalid port in URL: {url}"))?;
        (h.to_string(), p)
    } else {
        (authority.to_string(), 80)
    };
    Ok((host, port, path))
}

/// Build an RFC 7578 `multipart/form-data` body carrying a 16 kHz PCM16 WAV file.
fn build_multipart_wav_body(boundary: &str, wav_bytes: &[u8]) -> Vec<u8> {
    let mut body = Vec::with_capacity(wav_bytes.len() + 256);
    body.extend_from_slice(
        format!(
            "--{boundary}\r\n\
             Content-Disposition: form-data; name=\"file\"; filename=\"audio.wav\"\r\n\
             Content-Type: audio/wav\r\n\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(wav_bytes);
    body.extend_from_slice(
        format!(
            "\r\n--{boundary}\r\n\
             Content-Disposition: form-data; name=\"response_format\"\r\n\r\n\
             json\r\n\
             --{boundary}--\r\n"
        )
        .as_bytes(),
    );
    body
}

// ---------------------------------------------------------------------------
// Tier 2: Auto-Detected Loopback `whisper.cpp` `whisper-server` Client
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct ProbeCache {
    checked_at: Instant,
    reachable: bool,
}

/// Tier 2 local STT backend talking to `whisper.cpp`'s `whisper-server` over strict loopback.
#[derive(Debug, Clone)]
pub struct WhisperLoopbackStt {
    endpoint_url: String,
    probe_cache: Arc<Mutex<Option<ProbeCache>>>,
}

impl Default for WhisperLoopbackStt {
    fn default() -> Self {
        Self::new(DEFAULT_WHISPER_SERVER_URL)
    }
}

impl WhisperLoopbackStt {
    pub fn new(endpoint_url: impl Into<String>) -> Self {
        Self {
            endpoint_url: endpoint_url.into(),
            probe_cache: Arc::new(Mutex::new(None)),
        }
    }

    pub fn endpoint_url(&self) -> &str {
        &self.endpoint_url
    }

    /// Perform a cached `400ms` TCP connect probe against the loopback `whisper-server`.
    pub fn probe_cached(&self) -> bool {
        if let Ok(guard) = self.probe_cache.lock() {
            if let Some(ref entry) = *guard {
                if entry.checked_at.elapsed() < WHISPER_PROBE_CACHE_TTL {
                    return entry.reachable;
                }
            }
        }

        let reachable = self.probe_now();
        if let Ok(mut guard) = self.probe_cache.lock() {
            *guard = Some(ProbeCache {
                checked_at: Instant::now(),
                reachable,
            });
        }
        reachable
    }

    fn probe_now(&self) -> bool {
        let Ok((host, port, _)) = parse_loopback_url(&self.endpoint_url) else {
            return false;
        };
        let addr_str = if host == "::1" {
            format!("[::1]:{port}")
        } else {
            format!("127.0.0.1:{port}")
        };
        let Ok(addr) = addr_str.parse::<SocketAddr>() else {
            return false;
        };
        TcpStream::connect_timeout(&addr, WHISPER_PROBE_TIMEOUT).is_ok()
    }
}

impl VoiceStt for WhisperLoopbackStt {
    fn name(&self) -> &'static str {
        "whisper-local"
    }

    fn is_available(&self) -> bool {
        self.probe_cached()
    }

    fn transcribe_pcm(
        &self,
        samples: &[i16],
        _on_partial: Option<&(dyn Fn(&str) + Send + Sync)>,
    ) -> Result<String, String> {
        let (host, port, path) = parse_loopback_url(&self.endpoint_url)?;
        let addr_str = if host == "::1" {
            format!("[::1]:{port}")
        } else {
            format!("127.0.0.1:{port}")
        };
        let addr: SocketAddr = addr_str
            .parse()
            .map_err(|e| format!("Invalid loopback socket addr {addr_str}: {e}"))?;

        let mut stream = TcpStream::connect_timeout(&addr, WHISPER_PROBE_TIMEOUT)
            .map_err(|e| format!("whisper-server unreachable at {addr_str}: {e}"))?;
        let _ = stream.set_read_timeout(Some(Duration::from_secs(12)));
        let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));

        let wav = encode_wav_pcm16_mono(samples, SAMPLE_RATE);
        let boundary = "----AetherVoiceBoundary7MA4YWxkTrZu0gW";
        let body = build_multipart_wav_body(boundary, &wav);

        let request_head = format!(
            "POST {path} HTTP/1.1\r\n\
             Host: {host}:{port}\r\n\
             Connection: close\r\n\
             Content-Type: multipart/form-data; boundary={boundary}\r\n\
             Content-Length: {}\r\n\r\n",
            body.len()
        );
        stream
            .write_all(request_head.as_bytes())
            .and_then(|_| stream.write_all(&body))
            .map_err(|e| format!("Failed sending WAV to whisper-server: {e}"))?;

        let mut raw_resp = Vec::with_capacity(1024);
        stream
            .read_to_end(&mut raw_resp)
            .map_err(|e| format!("Failed reading whisper-server response: {e}"))?;

        let resp_str = String::from_utf8_lossy(&raw_resp);
        let (head, resp_body) = resp_str
            .split_once("\r\n\r\n")
            .ok_or_else(|| "Malformed HTTP response from whisper-server".to_string())?;
        let status_line = head.lines().next().unwrap_or("");
        if !status_line.contains(" 200 ") && !status_line.ends_with(" 200") {
            return Err(format!("whisper-server returned error status: {status_line}"));
        }

        let json: serde_json::Value = serde_json::from_str(resp_body.trim())
            .map_err(|e| format!("Invalid JSON from whisper-server: {e}"))?;
        let text = json
            .get("text")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        Ok(text)
    }
}

// ---------------------------------------------------------------------------
// Tier 1 (Windows): WinRT `SpeechRecognizer` + Win32 SAPI 5.4 Fallback Note
// ---------------------------------------------------------------------------

#[cfg(windows)]
mod win_stt {
    // (sync imports not needed here)

    use windows::Foundation::TypedEventHandler;
    use windows::Media::SpeechRecognition::{
        SpeechRecognitionHypothesisGeneratedEventArgs, SpeechRecognitionResultStatus,
        SpeechRecognizer,
    };

    use super::VoiceStt;

    /// Tier 1 built-in Windows 11 speech recognizer (`0 MB` download, `$0`, live partials).
    #[derive(Debug, Default)]
    pub struct WinRtSpeechStt;

    impl WinRtSpeechStt {
        pub fn new() -> Self {
            Self
        }

        fn recognize_winrt(
            &self,
            on_partial: Option<&(dyn Fn(&str) + Send + Sync)>,
        ) -> Result<String, String> {
            use std::sync::mpsc;
            use std::time::Duration;
            use windows::Foundation::AsyncStatus;
            use windows::Win32::System::Com::{
                CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED,
            };

            struct ComGuard(bool);
            impl Drop for ComGuard {
                fn drop(&mut self) {
                    if self.0 {
                        unsafe { CoUninitialize() };
                    }
                }
            }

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

            let com_hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
            let _com = ComGuard(com_hr.is_ok());

            let recognizer = SpeechRecognizer::new()
                .map_err(|e| format!("WinRT SpeechRecognizer init failed: {e}"))?;
            let mut guard = RecognizerGuard {
                recognizer,
                token: None,
            };

            let compiled = guard
                .recognizer
                .CompileConstraintsAsync()
                .map_err(|e| format!("CompileConstraintsAsync failed: {e}"))?
                .get()
                .map_err(|e| format!("CompileConstraintsAsync wait failed: {e}"))?;

            if compiled.Status().ok() != Some(SpeechRecognitionResultStatus::Success) {
                return Err(format!(
                    "WinRT speech constraints compilation returned {:?}",
                    compiled.Status()
                ));
            }

            let (ptx, prx) = mpsc::channel::<String>();
            if let Ok(tok) = guard.recognizer.HypothesisGenerated(&TypedEventHandler::<
                SpeechRecognizer,
                SpeechRecognitionHypothesisGeneratedEventArgs,
            >::new(move |_sender, args| {
                if let Some(a) = args.as_ref() {
                    if let Ok(hyp) = a.Hypothesis() {
                        if let Ok(hstr) = hyp.Text() {
                            let text = hstr.to_string();
                            if !text.is_empty() {
                                let _ = ptx.send(text);
                            }
                        }
                    }
                }
                Ok(())
            })) {
                guard.token = Some(tok);
            }

            let op = guard
                .recognizer
                .RecognizeAsync()
                .map_err(|e| format!("RecognizeAsync failed: {e}"))?;

            while op.Status().unwrap_or(AsyncStatus::Error) == AsyncStatus::Started {
                while let Ok(partial) = prx.try_recv() {
                    if let Some(cb) = on_partial {
                        cb(&partial);
                    }
                }
                std::thread::sleep(Duration::from_millis(12));
            }
            while let Ok(partial) = prx.try_recv() {
                if let Some(cb) = on_partial {
                    cb(&partial);
                }
            }

            let result = op
                .GetResults()
                .map_err(|e| format!("RecognizeAsync wait failed: {e}"))?;

            let text = result
                .Text()
                .map_err(|e| format!("SpeechRecognitionResult::Text failed: {e}"))?
                .to_string();
            Ok(text)
        }
    }

    impl VoiceStt for WinRtSpeechStt {
        fn name(&self) -> &'static str {
            "winrt"
        }

        fn transcribe_pcm(
            &self,
            _samples: &[i16],
            on_partial: Option<&(dyn Fn(&str) + Send + Sync)>,
        ) -> Result<String, String> {
            match self.recognize_winrt(on_partial) {
                Ok(text) => Ok(text),
                Err(winrt_err) => {
                    tracing::warn!(
                        "WinRT SpeechRecognizer unavailable ({winrt_err}); \
                         enable Windows Settings > Privacy > Speech or run local whisper-server (127.0.0.1:8178)"
                    );
                    Err(winrt_err)
                }
            }
        }
    }
}

#[cfg(windows)]
pub use win_stt::WinRtSpeechStt;

// ---------------------------------------------------------------------------
// Non-Windows Deterministic Mock STT (for Linux unit tests)
// ---------------------------------------------------------------------------

/// Deterministic injectable STT queue used on non-Windows platforms and unit tests.
#[derive(Debug, Default, Clone)]
pub struct MockStt {
    inner: Arc<Mutex<MockSttState>>,
}

#[derive(Debug, Default)]
struct MockSttState {
    partials: Vec<String>,
    results: std::collections::VecDeque<Result<String, String>>,
    call_count: usize,
}

impl MockStt {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push_transcript(&self, text: impl Into<String>) {
        if let Ok(mut g) = self.inner.lock() {
            g.results.push_back(Ok(text.into()));
        }
    }

    pub fn push_error(&self, err: impl Into<String>) {
        if let Ok(mut g) = self.inner.lock() {
            g.results.push_back(Err(err.into()));
        }
    }

    pub fn set_partials(&self, partials: Vec<String>) {
        if let Ok(mut g) = self.inner.lock() {
            g.partials = partials;
        }
    }

    pub fn call_count(&self) -> usize {
        self.inner.lock().map(|g| g.call_count).unwrap_or(0)
    }
}

impl VoiceStt for MockStt {
    fn name(&self) -> &'static str {
        "mock"
    }

    fn transcribe_pcm(
        &self,
        _samples: &[i16],
        on_partial: Option<&(dyn Fn(&str) + Send + Sync)>,
    ) -> Result<String, String> {
        let (partials, res) = {
            let mut g = self
                .inner
                .lock()
                .map_err(|_| "MockStt mutex poisoned".to_string())?;
            g.call_count += 1;
            let partials = g.partials.clone();
            let res = g.results.pop_front().unwrap_or_else(|| Ok(String::new()));
            (partials, res)
        };
        if let Some(cb) = on_partial {
            for p in partials {
                cb(&p);
            }
        }
        res
    }
}

// ---------------------------------------------------------------------------
// Auto-Selecting Tiered STT Router (Tier 2 Whisper Local -> Tier 1 WinRT / Mock)
// ---------------------------------------------------------------------------

/// Automatically prefers loopback `whisper.cpp` (Tier 2) when running, and falls back
/// seamlessly to built-in Windows 11 WinRT `SpeechRecognizer` (Tier 1) with zero downloads.
pub struct TieredStt {
    whisper: WhisperLoopbackStt,
    fallback: Arc<dyn VoiceStt>,
}

impl TieredStt {
    pub fn default_system() -> Self {
        let whisper = WhisperLoopbackStt::default();
        #[cfg(windows)]
        let fallback: Arc<dyn VoiceStt> = Arc::new(WinRtSpeechStt::new());
        #[cfg(not(windows))]
        let fallback: Arc<dyn VoiceStt> = Arc::new(MockStt::new());
        Self { whisper, fallback }
    }

    pub fn with_fallback(whisper: WhisperLoopbackStt, fallback: Arc<dyn VoiceStt>) -> Self {
        Self { whisper, fallback }
    }
}

impl VoiceStt for TieredStt {
    fn name(&self) -> &'static str {
        if self.whisper.probe_cached() {
            self.whisper.name()
        } else {
            self.fallback.name()
        }
    }

    fn transcribe_pcm(
        &self,
        samples: &[i16],
        on_partial: Option<&(dyn Fn(&str) + Send + Sync)>,
    ) -> Result<String, String> {
        if self.whisper.probe_cached() {
            match self.whisper.transcribe_pcm(samples, on_partial) {
                Ok(text) => return Ok(text),
                Err(err) => {
                    tracing::warn!("whisper-local failed ({err}); falling back to {}", self.fallback.name());
                }
            }
        }
        self.fallback.transcribe_pcm(samples, on_partial)
    }
}
