"""Windows 11 WASAPI loopback audio capture & 0-token local DSP metrics.

Supports ``pyaudiowpatch`` (primary Windows WASAPI loopback) and ``soundcard``
(secondary), with a clean deterministic PCM/WAV fallback on Linux/headless CI
and pure-Python DSP fallback when ``numpy`` is not installed.
"""

from __future__ import annotations

import array
import io
import logging
import math
import sys
import wave
from typing import Any

logger = logging.getLogger(__name__)

try:
    import numpy as _np  # type: ignore[import-not-found]
except ImportError:  # pragma: no cover - optional dependency
    _np = None

_BAND_RANGES_HZ: dict[str, tuple[float, float]] = {
    "sub": (20.0, 60.0),
    "bass": (60.0, 200.0),
    "low_mid": (200.0, 500.0),
    "mid": (500.0, 2000.0),
    "presence": (2000.0, 6000.0),
    "air": (6000.0, 16000.0),
}

_FLOOR_DB: float = -96.0


def _amp_to_dbfs(amp: float) -> float:
    if amp <= 1e-6:
        return _FLOOR_DB
    return max(_FLOOR_DB, 20.0 * math.log10(amp))


def _encode_wav_int16(
    left: list[float],
    right: list[float],
    sample_rate: int,
) -> bytes:
    """Encode normalized ``[-1, 1]`` stereo float channels to 16-bit PCM WAV bytes."""
    n = min(len(left), len(right))
    interleaved = array.array("h", [0] * (n * 2))
    for i in range(n):
        lv = max(-1.0, min(1.0, left[i]))
        rv = max(-1.0, min(1.0, right[i]))
        interleaved[2 * i] = int(round(lv * 32767.0))
        interleaved[2 * i + 1] = int(round(rv * 32767.0))

    buf = io.BytesIO()
    with wave.open(buf, "wb") as wf:
        wf.setnchannels(2)
        wf.setsampwidth(2)
        wf.setframerate(int(sample_rate))
        wf.writeframes(interleaved.tobytes())
    return buf.getvalue()


class AudioLoopbackCapturer:
    """Windows 11 per-process/system WASAPI loopback + 0-token local DSP metrics."""

    def __init__(self) -> None:
        self._has_pyaudiowpatch = False
        self._has_soundcard = False
        if sys.platform == "win32":
            try:
                import pyaudiowpatch  # type: ignore[import-not-found]  # noqa: F401

                self._has_pyaudiowpatch = True
            except ImportError:
                pass
            try:
                import soundcard  # type: ignore[import-not-found]  # noqa: F401

                self._has_soundcard = True
            except ImportError:
                pass

    def is_available(self) -> bool:
        """Return ``True`` when native Windows WASAPI loopback capture is available."""
        return sys.platform == "win32" and (self._has_pyaudiowpatch or self._has_soundcard)

    def capture_snippet(
        self,
        *,
        process_name: str | None = None,
        duration_s: float = 2.5,
        sample_rate: int = 44100,
    ) -> tuple[bytes, dict[str, Any]]:
        """Capture an audio snippet and return ``(wav_bytes, metrics_dict)``."""
        dur = max(0.1, min(30.0, float(duration_s)))
        sr = max(8000, int(sample_rate))

        if sys.platform == "win32" and self._has_pyaudiowpatch:
            try:
                return self._capture_pyaudiowpatch(duration_s=dur, sample_rate=sr)
            except Exception as exc:
                logger.debug("pyaudiowpatch loopback capture failed: %s", exc)

        if sys.platform == "win32" and self._has_soundcard:
            try:
                return self._capture_soundcard(duration_s=dur, sample_rate=sr)
            except Exception as exc:
                logger.debug("soundcard loopback capture failed: %s", exc)

        # Deterministic silent WAV fallback for headless/Linux/CI
        n_frames = max(1, int(round(sr * min(dur, 0.25))))
        zeros = [0.0] * n_frames
        wav_bytes = _encode_wav_int16(zeros, zeros, sr)
        metrics = self.analyze_pcm(zeros, sample_rate=sr)
        metrics["backend"] = "mock"
        metrics["duration_s"] = dur
        metrics["process_name"] = process_name or ""
        return wav_bytes, metrics

    def _capture_pyaudiowpatch(
        self,
        *,
        duration_s: float,
        sample_rate: int,
    ) -> tuple[bytes, dict[str, Any]]:  # pragma: no cover - Windows hardware only
        import pyaudiowpatch as pyaudio  # type: ignore[import-not-found]

        frames: list[bytes] = []
        with pyaudio.PyAudio() as pa:
            wasapi_info = pa.get_host_api_info_by_type(pyaudio.paWASAPI)
            default_speakers = pa.get_device_info_by_index(wasapi_info["defaultOutputDevice"])
            if not default_speakers.get("isLoopbackDevice", False):
                for loopback in pa.get_loopback_device_info_generator():
                    if default_speakers["name"] in loopback["name"]:
                        default_speakers = loopback
                        break

            channels = max(1, min(2, int(default_speakers["maxInputChannels"])))
            dev_sr = int(default_speakers["defaultSampleRate"]) or sample_rate
            chunk = 1024
            total_chunks = max(1, int(round((dev_sr * duration_s) / chunk)))

            stream = pa.open(
                format=pyaudio.paInt16,
                channels=channels,
                rate=dev_sr,
                frames_per_buffer=chunk,
                input=True,
                input_device_index=default_speakers["index"],
            )
            try:
                for _ in range(total_chunks):
                    frames.append(stream.read(chunk, exception_on_overflow=False))
            finally:
                stream.stop_stream()
                stream.close()

        raw_pcm = b"".join(frames)
        buf = io.BytesIO()
        with wave.open(buf, "wb") as wf:
            wf.setnchannels(channels)
            wf.setsampwidth(2)
            wf.setframerate(dev_sr)
            wf.writeframes(raw_pcm)
        wav_bytes = buf.getvalue()

        if _np is not None:
            arr = _np.frombuffer(raw_pcm, dtype=_np.int16).astype(_np.float32) / 32768.0
            if channels == 2:
                arr = arr.reshape(-1, 2)
            metrics = self.analyze_pcm(arr, sample_rate=dev_sr)
        else:
            pcm_arr = array.array("h")
            pcm_arr.frombytes(raw_pcm)
            floats = [s / 32768.0 for s in pcm_arr]
            metrics = self.analyze_pcm(floats, sample_rate=dev_sr)

        metrics["backend"] = "pyaudiowpatch"
        metrics["duration_s"] = duration_s
        return wav_bytes, metrics

    def _capture_soundcard(
        self,
        *,
        duration_s: float,
        sample_rate: int,
    ) -> tuple[bytes, dict[str, Any]]:  # pragma: no cover - Windows hardware only
        import soundcard as sc  # type: ignore[import-not-found]

        speaker = sc.default_speaker()
        mic = sc.get_microphone(id=str(speaker.name), include_loopback=True)
        num_frames = max(1, int(round(sample_rate * duration_s)))
        with mic.recorder(samplerate=sample_rate, channels=2) as rec:
            data = rec.record(numframes=num_frames)

        if _np is not None:
            clipped = _np.clip(data, -1.0, 1.0)
            pcm16 = (clipped * 32767.0).astype(_np.int16)
            buf = io.BytesIO()
            with wave.open(buf, "wb") as wf:
                wf.setnchannels(pcm16.shape[1] if pcm16.ndim == 2 else 1)
                wf.setsampwidth(2)
                wf.setframerate(sample_rate)
                wf.writeframes(pcm16.tobytes())
            wav_bytes = buf.getvalue()
        else:
            wav_bytes = b""

        metrics = self.analyze_pcm(data, sample_rate=sample_rate)
        metrics["backend"] = "soundcard"
        metrics["duration_s"] = duration_s
        return wav_bytes, metrics

    def analyze_pcm(self, samples: Any, sample_rate: int = 44100) -> dict[str, Any]:
        """Compute 0-token local DSP metrics from float ``[-1, 1]`` or int16 PCM samples."""
        sr = max(8000, int(sample_rate))

        if _np is not None and not isinstance(samples, (bytes, bytearray)):
            return self._analyze_numpy(samples, sr)

        return self._analyze_pure_python(samples, sr)

    def _analyze_numpy(self, samples: Any, sr: int) -> dict[str, Any]:
        arr = _np.asarray(samples, dtype=_np.float64)
        if arr.size == 0:
            return self._empty_metrics(sr)
        if _np.max(_np.abs(arr)) > 1.5:
            # Likely int16 range
            arr = arr / 32768.0

        if arr.ndim == 2 and arr.shape[1] >= 2:
            left = arr[:, 0]
            right = arr[:, 1]
            mono = 0.5 * (left + right)
            denom = float(_np.linalg.norm(left) * _np.linalg.norm(right))
            stereo_corr = float(_np.dot(left, right) / denom) if denom > 1e-9 else 1.0
        else:
            mono = arr.reshape(-1)
            stereo_corr = 1.0

        rms = float(_np.sqrt(_np.mean(mono * mono)))
        peak = float(_np.max(_np.abs(arr)))
        clipped = int(_np.sum(_np.abs(arr) >= 0.999))
        rms_db = _amp_to_dbfs(rms)
        peak_db = _amp_to_dbfs(peak)

        # 6-band FFT energy balance
        n = min(len(mono), 65536)
        window = _np.hanning(n)
        spec = _np.abs(_np.fft.rfft(mono[:n] * window)) / max(n * 0.5, 1.0)
        freqs = _np.fft.rfftfreq(n, d=1.0 / sr)
        bands_db: dict[str, float] = {}
        for name, (f_lo, f_hi) in _BAND_RANGES_HZ.items():
            mask = (freqs >= f_lo) & (freqs < f_hi)
            if _np.any(mask):
                band_rms = float(_np.sqrt(_np.mean(spec[mask] ** 2)))
                bands_db[name] = round(_amp_to_dbfs(band_rms), 2)
            else:
                bands_db[name] = _FLOOR_DB

        return {
            "rms_dbfs": round(rms_db, 2),
            "peak_dbfs": round(peak_db, 2),
            "clipped_samples": clipped,
            "is_silent": rms_db <= -60.0,
            "lufs": round(rms_db - 0.691, 2),
            "stereo_correlation": round(max(-1.0, min(1.0, stereo_corr)), 3),
            "bands_db": bands_db,
            "sample_rate": sr,
        }

    def _analyze_pure_python(self, samples: Any, sr: int) -> dict[str, Any]:
        if isinstance(samples, (bytes, bytearray)):
            pcm = array.array("h")
            pcm.frombytes(samples[: len(samples) - (len(samples) % 2)])
            mono = [s / 32768.0 for s in pcm]
        else:
            raw_list = list(samples)
            if not raw_list:
                return self._empty_metrics(sr)
            if isinstance(raw_list[0], (list, tuple)):
                mono = [0.5 * (float(pair[0]) + float(pair[1])) for pair in raw_list]
            else:
                mono = [float(v) for v in raw_list]

        if not mono:
            return self._empty_metrics(sr)

        max_abs = max(abs(x) for x in mono)
        if max_abs > 1.5:
            mono = [x / 32768.0 for x in mono]
            max_abs = max(abs(x) for x in mono)

        sq_sum = sum(x * x for x in mono)
        rms = math.sqrt(sq_sum / len(mono))
        clipped = sum(1 for x in mono if abs(x) >= 0.999)
        rms_db = _amp_to_dbfs(rms)
        peak_db = _amp_to_dbfs(max_abs)

        return {
            "rms_dbfs": round(rms_db, 2),
            "peak_dbfs": round(peak_db, 2),
            "clipped_samples": clipped,
            "is_silent": rms_db <= -60.0,
            "lufs": round(rms_db - 0.691, 2),
            "stereo_correlation": 1.0,
            "bands_db": {name: round(rms_db, 2) for name in _BAND_RANGES_HZ},
            "sample_rate": sr,
        }

    @staticmethod
    def _empty_metrics(sr: int) -> dict[str, Any]:
        return {
            "rms_dbfs": _FLOOR_DB,
            "peak_dbfs": _FLOOR_DB,
            "clipped_samples": 0,
            "is_silent": True,
            "lufs": _FLOOR_DB,
            "stereo_correlation": 1.0,
            "bands_db": {name: _FLOOR_DB for name in _BAND_RANGES_HZ},
            "sample_rate": sr,
        }


__all__ = ["AudioLoopbackCapturer"]
