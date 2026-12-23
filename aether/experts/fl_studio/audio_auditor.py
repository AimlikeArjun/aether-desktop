"""0-Token FL Studio Audio-Aware DSP Auditor.

Captures live playback via ``aether.platform.audio.AudioLoopbackCapturer``
(Windows 11 WASAPI loopback) OR accepts raw float32/int16 PCM arrays directly
for deterministic cross-platform testing on Linux/macOS/CI.

Computes producer-grade 0-token DSP telemetry:
- Peak dBFS, RMS dBFS, approximate integrated LUFS, crest factor (dB)
- Digital clipping sample count & silence detection
- Stereo phase correlation (mono compatibility)
- 6-band frequency balance:
  ``sub`` (20–60 Hz), ``bass`` (60–250 Hz), ``low_mid`` (250–500 Hz),
  ``mid`` (500 Hz–2 kHz), ``high_mid`` (2–6 kHz), ``air`` (6–16 kHz)
- Kick-vs-808 low-end mud ratio & actionable mix diagnosis
- Validated ``aether.models.AuditVerdict`` pass/warn/fail decision
"""

from __future__ import annotations

import array
import io
import logging
import math
import wave
from typing import Any

from aether.models import AuditVerdict
from aether.platform.audio import AudioLoopbackCapturer

logger = logging.getLogger(__name__)

try:
    import numpy as _np  # type: ignore[import-not-found]
except ImportError:  # pragma: no cover - optional dependency
    _np = None

_FLOOR_DB: float = -96.0

# 6-band producer frequency map matching auditor_rubric.md
SIX_BANDS_HZ: dict[str, tuple[float, float]] = {
    "sub": (20.0, 60.0),
    "bass": (60.0, 250.0),
    "low_mid": (250.0, 500.0),
    "mid": (500.0, 2000.0),
    "high_mid": (2000.0, 6000.0),
    "air": (6000.0, 16000.0),
}

# Genre target LUFS ranges (approximate integrated loudness)
GENRE_LUFS_TARGETS: dict[str, tuple[float, float]] = {
    "trap": (-14.5, -7.5),
    "drill": (-14.5, -7.5),
    "house": (-14.0, -7.5),
    "synthwave": (-14.5, -8.0),
    "boombap": (-17.0, -9.5),
    "lofi": (-18.0, -10.5),
}


def _amp_to_dbfs(amp: float) -> float:
    if amp <= 1e-6:
        return _FLOOR_DB
    return max(_FLOOR_DB, 20.0 * math.log10(amp))


def _decode_wav_to_float(wav_bytes: bytes) -> tuple[Any, int]:
    """Decode PCM WAV bytes into float32 numpy array (or Python float list) + sample_rate."""
    if not wav_bytes:
        return [], 44100
    with wave.open(io.BytesIO(wav_bytes), "rb") as wf:
        channels = wf.getnchannels()
        sampwidth = wf.getsampwidth()
        sr = wf.getframerate()
        raw = wf.readframes(wf.getnframes())

    if not raw or sampwidth != 2:
        return [], sr

    if _np is not None:
        arr = _np.frombuffer(raw, dtype=_np.int16).astype(_np.float32) / 32768.0
        if channels >= 2:
            n_frames = (arr.size // channels) * channels
            arr = arr[:n_frames].reshape(-1, channels)
        return arr, sr

    pcm = array.array("h")
    pcm.frombytes(raw[: len(raw) - (len(raw) % 2)])
    floats = [s / 32768.0 for s in pcm]
    if channels == 2:
        pairs = [(floats[i], floats[i + 1]) for i in range(0, len(floats) - 1, 2)]
        return pairs, sr
    return floats, sr


class FLAudioAuditor:
    """0-token WASAPI loopback & local DSP mix auditor for FL Studio."""

    def __init__(self, capturer: AudioLoopbackCapturer | None = None) -> None:
        self._capturer = capturer if capturer is not None else AudioLoopbackCapturer()

    def is_capture_available(self) -> bool:
        """Return True when native Windows WASAPI loopback capture is available."""
        return bool(self._capturer.is_available())

    def analyze_samples(
        self,
        samples: Any,
        sample_rate: int = 44100,
        *,
        genre: str = "trap",
    ) -> dict[str, Any]:
        """Compute full 0-token producer DSP metrics on a PCM buffer."""
        sr = max(8000, int(sample_rate))
        if _np is not None and not isinstance(samples, (bytes, bytearray)):
            metrics = self._analyze_numpy(samples, sr)
        else:
            metrics = self._analyze_pure_python(samples, sr)

        metrics["genre"] = str(genre or "trap").strip().lower()
        verdict = self.evaluate_metrics(metrics, genre=metrics["genre"])
        metrics["passed"] = verdict.passed
        metrics["severity"] = verdict.severity
        metrics["feedback"] = verdict.feedback
        return metrics

    def evaluate_metrics(
        self,
        metrics: dict[str, Any],
        *,
        genre: str = "trap",
    ) -> AuditVerdict:
        """Turn DSP telemetry into a structured producer pass/warn/fail ``AuditVerdict``."""
        hard_fails: list[str] = []
        warnings: list[str] = []
        recommendations: list[str] = []

        is_silent = bool(metrics.get("is_silent", False))
        rms_db = float(metrics.get("rms_dbfs", _FLOOR_DB))
        peak_db = float(metrics.get("peak_dbfs", _FLOOR_DB))
        clipped = int(metrics.get("clipped_samples", 0) or 0)
        lufs = float(metrics.get("lufs", _FLOOR_DB))
        crest = float(metrics.get("crest_factor_db", 0.0))
        corr = float(metrics.get("stereo_correlation", 1.0))
        mud = metrics.get("low_end_mud_check") or {}

        # 1. Audibility gate (hard fail)
        if is_silent or rms_db <= -55.0:
            hard_fails.append(
                f"Output is silent (RMS {rms_db:.1f} dBFS <= -55 dBFS)."
            )
            recommendations.append(
                "Verify FL Studio transport is playing (Space), check Pattern vs Song mode (L), "
                "and confirm channels/Master tracks are unmuted."
            )

        # 2. Digital clipping & headroom gate (hard fail)
        if clipped > 0 or peak_db > -0.3:
            hard_fails.append(
                f"Digital clipping/redlining detected (peak {peak_db:.2f} dBFS, {clipped} clipped samples)."
            )
            recommendations.append(
                "Lower Master or drum/808 bus faders below 0.8 via fl_set_mixer_volume or engage Fruity Soft Clipper."
            )

        if not is_silent and rms_db > -55.0:
            # 3. Kick vs 808 low-end mud check
            if bool(mud.get("is_muddy", False)):
                ratio = float(mud.get("mud_ratio_db", 0.0))
                warnings.append(
                    f"Low-end mud buildup in 250-500 Hz (+{ratio:.1f} dB over mid band)."
                )
                recommendations.append(
                    "High-pass chords/melody at 120-180 Hz, enable Cut Itself on 808, and carve 250-400 Hz."
                )

            # 4. Stereo mono compatibility
            if corr < 0.15:
                warnings.append(
                    f"Low stereo phase correlation ({corr:.2f} < 0.15); risk of mono phase cancellation."
                )
                recommendations.append(
                    "Narrow sub/808 bass below 120 Hz to mono and reduce extreme stereo widening."
                )

            # 5. Dynamic punch / over-compression check
            if crest < 3.5:
                warnings.append(
                    f"Over-compressed/squashed dynamics (crest factor {crest:.1f} dB < 3.5 dB)."
                )
                recommendations.append(
                    "Back off master limiter/compressor drive to restore transient punch (6-14 dB crest)."
                )

            # 6. Genre loudness target check (soft guidance)
            g_key = str(genre or "trap").strip().lower()
            lo_lufs, hi_lufs = GENRE_LUFS_TARGETS.get(g_key, (-16.0, -8.0))
            if lufs < lo_lufs - 6.0:
                warnings.append(
                    f"Mix is very quiet for {g_key} ({lufs:.1f} LUFS; target {lo_lufs:.0f} to {hi_lufs:.0f} LUFS)."
                )
            elif lufs > hi_lufs + 2.5:
                warnings.append(
                    f"Mix is overly hot for {g_key} ({lufs:.1f} LUFS; target {lo_lufs:.0f} to {hi_lufs:.0f} LUFS)."
                )

        metrics["recommendations"] = recommendations

        if hard_fails:
            all_msgs = hard_fails + warnings
            return AuditVerdict(
                passed=False,
                severity="fail",
                confidence=0.95,
                feedback=" ".join(all_msgs),
                requires_replan=True,
                audio_metrics=metrics,
            )

        if warnings:
            return AuditVerdict(
                passed=False,
                severity="warn",
                confidence=0.88,
                feedback=" ".join(warnings),
                requires_replan=len(warnings) >= 2,
                audio_metrics=metrics,
            )

        return AuditVerdict(
            passed=True,
            severity="ok",
            confidence=0.93,
            feedback=(
                f"Mix DSP healthy (peak {peak_db:.1f} dBFS, RMS {rms_db:.1f} dBFS, "
                f"~{lufs:.1f} LUFS, crest {crest:.1f} dB, zero clipping)."
            ),
            requires_replan=False,
            audio_metrics=metrics,
        )

    def audit_buffer(
        self,
        samples: Any,
        sample_rate: int = 44100,
        *,
        genre: str = "trap",
    ) -> AuditVerdict:
        """Analyze raw float32/int16 PCM samples and return a validated ``AuditVerdict``."""
        metrics = self.analyze_samples(samples, sample_rate=sample_rate, genre=genre)
        return self.evaluate_metrics(metrics, genre=genre)

    def audit_playback(
        self,
        *,
        duration_s: float = 2.5,
        process_name: str | None = "FL64.exe",
        genre: str = "trap",
        sample_rate: int = 44100,
    ) -> tuple[bytes, dict[str, Any]]:
        """Capture playback via WASAPI loopback and return ``(wav_bytes, metrics_dict)``.

        Signature matches ``aether.core.auditor.ContinuousAuditor._capture_and_analyze_audio``.
        """
        wav_bytes, base_metrics = self._capturer.capture_snippet(
            process_name=process_name,
            duration_s=duration_s,
            sample_rate=sample_rate,
        )
        decoded, decoded_sr = _decode_wav_to_float(wav_bytes)
        metrics = self.analyze_samples(decoded, sample_rate=decoded_sr, genre=genre)
        metrics["backend"] = base_metrics.get("backend", "unknown")
        metrics["duration_s"] = base_metrics.get("duration_s", duration_s)
        metrics["process_name"] = process_name or ""
        return wav_bytes, metrics

    def audit_to_tool_result(
        self,
        *,
        genre: str = "trap",
        duration_s: float = 2.5,
        process_name: str = "FL64.exe",
    ) -> dict[str, Any]:
        """Expert tool entry point returning JSON-serializable audit verdict & DSP metrics."""
        wav_bytes, metrics = self.audit_playback(
            duration_s=duration_s,
            process_name=process_name,
            genre=genre,
        )
        verdict = self.evaluate_metrics(metrics, genre=genre)
        return {
            "ok": True,
            "wav_bytes_len": len(wav_bytes),
            "verdict": verdict.model_dump(mode="json"),
            "metrics": metrics,
        }

    # -----------------------------------------------------------------------
    # DSP Internals
    # -----------------------------------------------------------------------

    def _compute_mud_check(self, bands_db: dict[str, float], is_silent: bool) -> dict[str, Any]:
        sub_db = bands_db.get("sub", _FLOOR_DB)
        bass_db = bands_db.get("bass", _FLOOR_DB)
        low_mid_db = bands_db.get("low_mid", _FLOOR_DB)
        mid_db = bands_db.get("mid", _FLOOR_DB)
        high_mid_db = bands_db.get("high_mid", _FLOOR_DB)

        # Compare 250-500 Hz buildup against mid clarity (500-2000 Hz) & sub/bass anchor
        mid_ref = max(mid_db, high_mid_db)
        mud_ratio_db = round(low_mid_db - mid_ref, 2)
        sub_vs_bass_db = round(sub_db - bass_db, 2)

        is_muddy = (
            not is_silent
            and low_mid_db > -34.0
            and mud_ratio_db > 7.5
        )
        advice = (
            "Carve 250-400 Hz on chords/808 and high-pass melodic stems around 140 Hz."
            if is_muddy
            else "Low-end separation looks clean."
        )
        return {
            "sub_db": round(sub_db, 2),
            "bass_db": round(bass_db, 2),
            "low_mid_db": round(low_mid_db, 2),
            "mid_db": round(mid_db, 2),
            "mud_ratio_db": mud_ratio_db,
            "sub_vs_bass_db": sub_vs_bass_db,
            "is_muddy": is_muddy,
            "advice": advice,
        }

    def _analyze_numpy(self, samples: Any, sr: int) -> dict[str, Any]:
        arr = _np.asarray(samples, dtype=_np.float64)
        if arr.size == 0:
            return self._empty_metrics(sr)
        if _np.max(_np.abs(arr)) > 1.5:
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
        is_silent = rms_db <= -55.0
        crest_db = max(0.0, peak_db - rms_db) if not is_silent else 0.0

        # 6-band FFT energy balance (Hanning-windowed Welch-like average over chunks)
        n_total = len(mono)
        fft_size = min(n_total, 16384)
        if fft_size < 64:
            bands_db = {name: round(rms_db, 2) for name in SIX_BANDS_HZ}
        else:
            hop = max(1, fft_size // 2)
            window = _np.hanning(fft_size)
            win_norm = float(_np.sqrt(_np.mean(window * window))) or 1.0
            starts = list(range(0, max(1, n_total - fft_size + 1), hop))[:8]
            power_accum = None
            for st in starts:
                seg = mono[st : st + fft_size]
                if len(seg) < fft_size:
                    seg = _np.pad(seg, (0, fft_size - len(seg)))
                mag = _np.abs(_np.fft.rfft(seg * window)) / (fft_size * 0.5 * win_norm)
                pwr = mag * mag
                power_accum = pwr if power_accum is None else (power_accum + pwr)

            mean_power = power_accum / max(1, len(starts))
            freqs = _np.fft.rfftfreq(fft_size, d=1.0 / sr)
            bands_db = {}
            for name, (f_lo, f_hi) in SIX_BANDS_HZ.items():
                mask = (freqs >= f_lo) & (freqs < f_hi)
                if _np.any(mask):
                    # Band RMS via Parseval energy sum over bins
                    band_amp = float(_np.sqrt(_np.sum(mean_power[mask]) * 0.5))
                    bands_db[name] = round(_amp_to_dbfs(band_amp), 2)
                else:
                    bands_db[name] = _FLOOR_DB

        # Approximate K-weighted LUFS (high-frequency +4 dB tilt approximation + -0.691 offset)
        lufs = round(rms_db - 0.691, 2) if not is_silent else _FLOOR_DB
        mud_check = self._compute_mud_check(bands_db, is_silent)

        return {
            "rms_dbfs": round(rms_db, 2),
            "peak_dbfs": round(peak_db, 2),
            "clipped_samples": clipped,
            "is_silent": is_silent,
            "lufs": lufs,
            "crest_factor_db": round(crest_db, 2),
            "stereo_correlation": round(max(-1.0, min(1.0, stereo_corr)), 3),
            "bands_db": bands_db,
            "low_end_mud_check": mud_check,
            "sample_rate": sr,
            "num_samples": int(len(mono)),
        }

    def _analyze_pure_python(self, samples: Any, sr: int) -> dict[str, Any]:
        if isinstance(samples, (bytes, bytearray)):
            pcm = array.array("h")
            pcm.frombytes(samples[: len(samples) - (len(samples) % 2)])
            mono = [s / 32768.0 for s in pcm]
            stereo_corr = 1.0
        else:
            raw_list = list(samples)
            if not raw_list:
                return self._empty_metrics(sr)
            if isinstance(raw_list[0], (list, tuple)) and len(raw_list[0]) >= 2:
                left = [float(p[0]) for p in raw_list]
                right = [float(p[1]) for p in raw_list]
                mono = [0.5 * (l + r) for l, r in zip(left, right)]
                nl = math.sqrt(sum(x * x for x in left))
                nr = math.sqrt(sum(x * x for x in right))
                stereo_corr = (sum(l * r for l, r in zip(left, right)) / (nl * nr)) if (nl * nr) > 1e-9 else 1.0
            else:
                mono = [float(v) for v in raw_list]
                stereo_corr = 1.0

        if not mono:
            return self._empty_metrics(sr)

        max_abs = max(abs(x) for x in mono)
        if max_abs > 1.5:
            mono = [x / 32768.0 for x in mono]
            max_abs = max(abs(x) for x in mono)

        rms = math.sqrt(sum(x * x for x in mono) / len(mono))
        clipped = sum(1 for x in mono if abs(x) >= 0.999)
        rms_db = _amp_to_dbfs(rms)
        peak_db = _amp_to_dbfs(max_abs)
        is_silent = rms_db <= -55.0
        crest_db = max(0.0, peak_db - rms_db) if not is_silent else 0.0
        bands_db = {name: round(rms_db, 2) for name in SIX_BANDS_HZ}
        mud_check = self._compute_mud_check(bands_db, is_silent)

        return {
            "rms_dbfs": round(rms_db, 2),
            "peak_dbfs": round(peak_db, 2),
            "clipped_samples": clipped,
            "is_silent": is_silent,
            "lufs": round(rms_db - 0.691, 2) if not is_silent else _FLOOR_DB,
            "crest_factor_db": round(crest_db, 2),
            "stereo_correlation": round(max(-1.0, min(1.0, stereo_corr)), 3),
            "bands_db": bands_db,
            "low_end_mud_check": mud_check,
            "sample_rate": sr,
            "num_samples": len(mono),
        }

    def _empty_metrics(self, sr: int) -> dict[str, Any]:
        bands_db = {name: _FLOOR_DB for name in SIX_BANDS_HZ}
        return {
            "rms_dbfs": _FLOOR_DB,
            "peak_dbfs": _FLOOR_DB,
            "clipped_samples": 0,
            "is_silent": True,
            "lufs": _FLOOR_DB,
            "crest_factor_db": 0.0,
            "stereo_correlation": 1.0,
            "bands_db": bands_db,
            "low_end_mud_check": self._compute_mud_check(bands_db, True),
            "sample_rate": sr,
            "num_samples": 0,
        }


__all__ = [
    "FLAudioAuditor",
    "GENRE_LUFS_TARGETS",
    "SIX_BANDS_HZ",
]
