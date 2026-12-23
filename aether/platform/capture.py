"""Ultra-fast Windows 11 screen capture with frame diffing & local privacy redaction.

Backend hierarchy:
1. ``dxcam`` (DXGI Desktop Duplication, ~4ms/frame, honors ``WDA_EXCLUDEFROMCAPTURE``)
2. ``mss`` (GDI BitBlt fallback, ~15ms/frame, honors ``WDA_EXCLUDEFROMCAPTURE``)
3. Synthetic Pillow desktop frame on Linux / headless CI so imports and tests
   always produce valid ``ScreenFrame`` objects with real JPEG bytes.

Vectorized ``numpy`` diffing is used automatically when ``numpy`` is installed,
with a fast Pillow thumbnail diff fallback when running in minimal environments.
"""

from __future__ import annotations

import hashlib
import io
import logging
import sys
import threading
import time
from typing import Any

from aether.models import ScreenFrame, UIElementInfo
from aether.platform.dpi import get_monitor_rects, get_virtual_screen_rect
from aether.platform.uia import UIAInspector

logger = logging.getLogger(__name__)

try:
    import numpy as _np  # type: ignore[import-not-found]
except ImportError:  # pragma: no cover - optional dependency
    _np = None

try:
    from PIL import Image, ImageDraw  # type: ignore[import-not-found]
except ImportError:  # pragma: no cover - optional dependency
    Image = None  # type: ignore[assignment]
    ImageDraw = None  # type: ignore[assignment]

MEDIA_RESOLUTION_WIDTHS: dict[str, int] = {
    "low": 768,
    "medium": 1024,
    "high": 1280,
    "ultra_high": 1920,
}

MEDIA_RESOLUTION_QUALITIES: dict[str, int] = {
    "low": 65,
    "medium": 72,
    "high": 78,
    "ultra_high": 84,
}

SENSITIVE_TITLE_KEYWORDS: tuple[str, ...] = (
    "1password",
    "bitwarden",
    "keepass",
    "lastpass",
    "dashlane",
    "proton pass",
    "incognito",
    "inprivate",
    "bank",
    "online banking",
    "password manager",
    "credential",
)

SENSITIVE_FIELD_KEYWORDS: tuple[str, ...] = (
    "password",
    "passcode",
    "pin code",
    "secret",
    "api key",
    "cvv",
    "ssn",
    "credit card",
)

# Minimal valid 1x1 JPEG bytes used only if Pillow is absent in a stripped runtime
_MINIMAL_JPEG_FALLBACK: bytes = (
    b"\xff\xd8\xff\xe0\x00\x10JFIF\x00\x01\x01\x00\x00\x01\x00\x01\x00\x00"
    b"\xff\xdb\x00C\x00\x08\x06\x06\x07\x06\x05\x08\x07\x07\x07\t\t\x08\n\x0c"
    b"\x14\r\x0c\x0b\x0b\x0c\x19\x12\x13\x0f\x14\x1d\x1a\x1f\x1e\x1d\x1a\x1c"
    b"\x1c $.' \",#\x1c\x1c(7),01444\x1f'9=82<.342\xff\xc0\x00\x0b\x08\x00\x01"
    b"\x00\x01\x01\x01\x11\x00\xff\xc4\x00\x14\x00\x01\x00\x00\x00\x00\x00\x00"
    b"\x00\x00\x00\x00\x00\x00\x00\x00\x00\x09\xff\xc4\x00\x14\x10\x01\x00\x00"
    b"\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\xff\xda\x00\x08"
    b"\x01\x01\x00\x00?\x00\xd2\xcf \xff\xd9"
)


def _is_sensitive_title(title: str) -> bool:
    lowered = (title or "").lower()
    return any(kw in lowered for kw in SENSITIVE_TITLE_KEYWORDS)


def _is_sensitive_element(el: UIElementInfo) -> bool:
    if el.control_type not in ("Edit", "Document"):
        return False
    haystack = f"{el.name} {el.automation_id}".lower()
    return any(kw in haystack for kw in SENSITIVE_FIELD_KEYWORDS)


class ScreenCapturer:
    """DXGI primary (``dxcam``) with ``mss`` fallback, fast diffing, and privacy masking."""

    def __init__(
        self,
        output_idx: int = 0,
        uia_inspector: UIAInspector | None = None,
        *,
        enable_privacy_mask: bool = True,
        mock_size: tuple[int, int] = (1920, 1080),
    ) -> None:
        self._output_idx = max(0, int(output_idx))
        self._uia = uia_inspector
        self._enable_privacy_mask = bool(enable_privacy_mask)
        self._mock_size = (max(64, int(mock_size[0])), max(64, int(mock_size[1])))

        self._lock = threading.Lock()
        self._closed = False
        self._backend: str = "mock"
        self._cam: Any = None
        self._mss: Any = None
        self._last_raw_rgb: Any = None
        self._last_monitor_rect: tuple[int, int, int, int] = (
            0,
            0,
            self._mock_size[0],
            self._mock_size[1],
        )
        self._prev_thumb: Any = None
        self._custom_mock_image: Any = None

        if sys.platform == "win32":
            self._init_win32_backend()

    @property
    def backend(self) -> str:
        """Active capture backend name: ``'dxcam'``, ``'mss'``, or ``'mock'``."""
        return self._backend

    def _init_win32_backend(self) -> None:
        # 1. Try dxcam (DXGI Desktop Duplication)
        try:
            import dxcam  # type: ignore[import-not-found]

            try:
                cam = dxcam.create(
                    output_idx=self._output_idx,
                    output_color="RGB",
                    backend="dxgi",
                    processor_backend="numpy",
                )
            except TypeError:
                cam = dxcam.create(output_idx=self._output_idx, output_color="RGB")

            if cam is not None:
                self._cam = cam
                self._backend = "dxcam"
                self._refresh_monitor_rect()
                return
        except Exception as exc:
            logger.debug("dxcam initialization failed, falling back to mss: %s", exc)

        # 2. Try mss (GDI BitBlt)
        try:
            import mss  # type: ignore[import-not-found]

            self._mss = mss.mss()
            self._backend = "mss"
            self._refresh_monitor_rect()
            return
        except Exception as exc:
            logger.debug("mss initialization failed, falling back to mock capturer: %s", exc)

        self._backend = "mock"

    def _refresh_monitor_rect(self) -> tuple[int, int, int, int]:
        if sys.platform == "win32":
            rects = get_monitor_rects()
            if rects:
                idx = min(self._output_idx, len(rects) - 1)
                l, t, r, b = rects[idx]
                self._last_monitor_rect = (l, t, max(1, r - l), max(1, b - t))
                return self._last_monitor_rect
            self._last_monitor_rect = get_virtual_screen_rect()
            return self._last_monitor_rect
        return self._last_monitor_rect

    def set_mock_image(self, image: Any) -> None:
        """Inject a custom PIL ``Image`` (or RGB numpy array) for deterministic Linux tests."""
        with self._lock:
            self._custom_mock_image = image
            if Image is not None and isinstance(image, Image.Image):
                self._last_monitor_rect = (0, 0, image.width, image.height)
            elif _np is not None and isinstance(image, _np.ndarray) and image.ndim == 3:
                self._last_monitor_rect = (0, 0, int(image.shape[1]), int(image.shape[0]))

    # ------------------------------------------------------------------
    # Raw RGB acquisition
    # ------------------------------------------------------------------

    def _build_synthetic_pil(self) -> Any:
        """Generate a clean dark-obsidian Windows 11 mock desktop image."""
        w, h = self._mock_size
        self._last_monitor_rect = (0, 0, w, h)
        if Image is None:
            return None

        img = Image.new("RGB", (w, h), color=(14, 16, 22))
        draw = ImageDraw.Draw(img)
        # Subtle atmospheric gradient bands & Windows 11 taskbar silhouette
        draw.rectangle((0, 0, w, int(h * 0.45)), fill=(18, 22, 32))
        draw.rectangle((48, 48, w - 48, h - 84), outline=(44, 52, 70), width=2)
        taskbar_y = h - 52
        draw.rectangle((0, taskbar_y, w, h), fill=(11, 13, 18))
        # Centered taskbar dock icons (Start, Search, Explorer)
        cx = w // 2
        draw.rounded_rectangle((cx - 110, taskbar_y + 10, cx - 78, h - 10), radius=6, fill=(56, 189, 248))
        draw.rounded_rectangle((cx - 66, taskbar_y + 10, cx + 66, h - 10), radius=10, fill=(28, 32, 44))
        draw.rounded_rectangle((cx + 78, taskbar_y + 10, cx + 110, h - 10), radius=6, fill=(251, 191, 36))
        return img

    def _grab_mss_pil(self) -> tuple[Any, tuple[int, int, int, int]] | None:
        """Grab a single frame via ``mss`` (used as primary fallback or first-frame DXGI seed)."""
        try:
            if self._mss is None:
                import mss  # type: ignore[import-not-found]

                self._mss = mss.mss()
            monitors = self._mss.monitors
            mon_idx = self._output_idx + 1
            if mon_idx >= len(monitors):
                mon_idx = 1 if len(monitors) > 1 else 0
            mon = monitors[mon_idx]
            raw = self._mss.grab(mon)
            rect = (int(mon["left"]), int(mon["top"]), int(mon["width"]), int(mon["height"]))
            self._last_monitor_rect = rect
            if Image is not None:
                img = Image.frombytes("RGB", raw.size, raw.bgra, "raw", "BGRX")
                return img, rect
        except Exception as exc:
            logger.debug("mss grab failed, using Pillow fallback: %s", exc)
        return None

    def _grab_pil_image(self) -> tuple[Any, tuple[int, int, int, int]]:
        """Capture the current frame as a PIL RGB Image + physical ``(l, t, w, h)``."""
        # Honor explicitly injected mock image (deterministic cross-platform tests)
        if self._custom_mock_image is not None:
            if Image is not None and isinstance(self._custom_mock_image, Image.Image):
                img = self._custom_mock_image.convert("RGB")
                return img, (0, 0, img.width, img.height)
            if _np is not None and isinstance(self._custom_mock_image, _np.ndarray) and Image is not None:
                img = Image.fromarray(self._custom_mock_image, mode="RGB")
                return img, (0, 0, img.width, img.height)

        if self._backend == "dxcam" and self._cam is not None:
            try:
                arr = self._cam.grab()
                if arr is not None:
                    self._last_raw_rgb = arr
                elif self._last_raw_rgb is not None:
                    arr = self._last_raw_rgb

                if arr is not None and Image is not None:
                    h, w = int(arr.shape[0]), int(arr.shape[1])
                    mon_l, mon_t, _, _ = self._last_monitor_rect
                    self._last_monitor_rect = (mon_l, mon_t, w, h)
                    return Image.fromarray(arr, mode="RGB"), self._last_monitor_rect

                # DXGI can return None on first grab if desktop has not repainted yet:
                # seed one frame from mss without disabling dxcam for subsequent frames.
                seeded = self._grab_mss_pil()
                if seeded is not None:
                    return seeded
            except Exception as exc:
                logger.debug("dxcam grab failed, falling back to mss: %s", exc)
                self._backend = "mss"

        if self._backend == "mss":
            grabbed = self._grab_mss_pil()
            if grabbed is not None:
                return grabbed

        # Synthetic fallback (Pillow)
        img = self._build_synthetic_pil()
        return img, self._last_monitor_rect

    # ------------------------------------------------------------------
    # Privacy masking, frame diffing & JPEG encoding
    # ------------------------------------------------------------------

    def _apply_privacy_redaction(
        self,
        img: Any,
        monitor_rect: tuple[int, int, int, int],
        active_title: str,
        elements: list[UIElementInfo],
        password_rects: list[tuple[int, int, int, int]],
    ) -> Any:
        if not self._enable_privacy_mask or img is None or ImageDraw is None:
            return img

        mon_l, mon_t, mon_w, mon_h = monitor_rect
        redact_boxes: list[tuple[int, int, int, int]] = []

        for l, t, r, b in password_rects:
            redact_boxes.append((l - mon_l, t - mon_t, r - mon_l, b - mon_t))

        for el in elements:
            if _is_sensitive_element(el):
                l, t, r, b = el.rect
                redact_boxes.append((l - mon_l, t - mon_t, r - mon_l, b - mon_t))

        sensitive_win = _is_sensitive_title(active_title)
        if not redact_boxes and not sensitive_win:
            return img

        masked = img.copy()
        draw = ImageDraw.Draw(masked)
        if sensitive_win:
            # Redact central content area while keeping taskbar / window chrome visible
            pad_x = int(mon_w * 0.04)
            pad_top = int(mon_h * 0.08)
            pad_bot = int(mon_h * 0.92)
            draw.rectangle((pad_x, pad_top, mon_w - pad_x, pad_bot), fill=(16, 19, 26))

        for x1, y1, x2, y2 in redact_boxes:
            cx1 = max(0, min(img.width, int(x1) - 2))
            cy1 = max(0, min(img.height, int(y1) - 2))
            cx2 = max(0, min(img.width, int(x2) + 2))
            cy2 = max(0, min(img.height, int(y2) + 2))
            if cx2 > cx1 and cy2 > cy1:
                draw.rectangle((cx1, cy1, cx2, cy2), fill=(16, 19, 26))
        return masked

    def _compute_diff_and_hash(self, img: Any, jpeg_bytes: bytes) -> tuple[float, str]:
        """Compute normalized ``diff_ratio`` in ``[0.0, 1.0]`` and a 16-char hash."""
        if img is None:
            h = hashlib.sha256(jpeg_bytes).hexdigest()[:16]
            diff = 1.0 if self._prev_thumb is None else (0.0 if self._prev_thumb == h else 1.0)
            self._prev_thumb = h
            return diff, h

        # Downsample to compact grayscale thumbnail for sub-2ms diffing
        thumb_img = img.resize((160, 90)).convert("L")
        thumb_bytes = thumb_img.tobytes()
        frame_hash = hashlib.sha256(thumb_bytes).hexdigest()[:16]

        if _np is not None:
            arr = _np.frombuffer(thumb_bytes, dtype=_np.uint8).astype(_np.int16)
            if self._prev_thumb is None or not isinstance(self._prev_thumb, _np.ndarray) or self._prev_thumb.shape != arr.shape:
                self._prev_thumb = arr
                return 1.0, frame_hash
            diff_ratio = float(_np.abs(arr - self._prev_thumb).mean() / 255.0)
            self._prev_thumb = arr
            return max(0.0, min(1.0, diff_ratio)), frame_hash

        # Pure-Python / Pillow fallback when numpy is absent
        if self._prev_thumb is None or not isinstance(self._prev_thumb, (bytes, bytearray)) or len(self._prev_thumb) != len(thumb_bytes):
            self._prev_thumb = thumb_bytes
            return 1.0, frame_hash

        total_diff = sum(abs(a - b) for a, b in zip(thumb_bytes, self._prev_thumb))
        diff_ratio = total_diff / (len(thumb_bytes) * 255.0)
        self._prev_thumb = thumb_bytes
        return max(0.0, min(1.0, diff_ratio)), frame_hash

    @staticmethod
    def _encode_jpeg(img: Any, *, max_width: int, jpeg_quality: int) -> bytes:
        if img is None:
            return _MINIMAL_JPEG_FALLBACK
        out = img
        if max_width > 0 and out.width > max_width:
            scale = max_width / float(out.width)
            new_h = max(1, int(round(out.height * scale)))
            resample = getattr(Image, "Resampling", Image).BILINEAR
            out = out.resize((max_width, new_h), resample=resample)
        buf = io.BytesIO()
        quality = max(20, min(95, int(jpeg_quality)))
        out.save(buf, format="JPEG", quality=quality, subsampling=2, optimize=False)
        return buf.getvalue()

    # ------------------------------------------------------------------
    # Public Capture Methods
    # ------------------------------------------------------------------

    def capture(
        self,
        *,
        include_uia: bool = True,
        jpeg_quality: int | None = None,
        max_width: int = 1024,
        media_resolution: str | None = None,
        roi_center: tuple[int, int] | None = None,
        roi_size: int = 320,
    ) -> ScreenFrame:
        """Capture a desktop ``ScreenFrame`` with optional UIA, privacy masking, and diff telemetry.

        Default payload targets ultra-fast Gemini Vision turns:
        ``low`` = 768px Q65, ``medium`` = 1024px Q72 (default), ``high`` = 1280px Q78.
        """
        with self._lock:
            res_key = media_resolution.lower() if media_resolution else "medium"
            target_width = (
                MEDIA_RESOLUTION_WIDTHS.get(res_key, max_width)
                if media_resolution
                else max_width
            )
            target_quality = (
                int(jpeg_quality)
                if jpeg_quality is not None
                else MEDIA_RESOLUTION_QUALITIES.get(res_key, 72)
            )

            img, monitor_rect = self._grab_pil_image()
            mon_l, mon_t, mon_w, mon_h = monitor_rect

            active_title = ""
            active_proc = ""
            uia_elements: list[UIElementInfo] = []
            password_rects: list[tuple[int, int, int, int]] = []

            if include_uia and self._uia is not None:
                try:
                    active_title, active_proc, uia_elements = self._uia.extract_foreground(
                        monitor_rect
                    )
                    password_rects = self._uia.last_password_rects
                except Exception as exc:
                    logger.debug("UIA inspection during capture failed: %s", exc)
            elif self._uia is not None:
                try:
                    active_title, active_proc = self._uia.get_active_window()
                except Exception:
                    pass

            masked = self._apply_privacy_redaction(
                img,
                monitor_rect,
                active_title,
                uia_elements,
                password_rects,
            )

            encode_img = masked
            if roi_center is not None and masked is not None:
                nx, ny = max(0, min(999, int(roi_center[0]))), max(0, min(999, int(roi_center[1])))
                cx = int(round((nx / 999.0) * max(masked.width - 1, 1)))
                cy = int(round((ny / 999.0) * max(masked.height - 1, 1)))
                half = max(32, int(roi_size) // 2)
                x1 = max(0, cx - half)
                y1 = max(0, cy - half)
                x2 = min(masked.width, cx + half)
                y2 = min(masked.height, cy + half)
                if x2 > x1 and y2 > y1:
                    encode_img = masked.crop((x1, y1, x2, y2))

            jpeg_bytes = self._encode_jpeg(
                encode_img,
                max_width=target_width,
                jpeg_quality=target_quality,
            )
            diff_ratio, frame_hash = self._compute_diff_and_hash(masked, jpeg_bytes)

            return ScreenFrame(
                width=max(1, mon_w),
                height=max(1, mon_h),
                monitor_left=mon_l,
                monitor_top=mon_t,
                jpeg_bytes=jpeg_bytes,
                frame_hash=frame_hash,
                diff_ratio=diff_ratio,
                active_window_title=active_title,
                active_process_name=active_proc,
                uia_elements=uia_elements,
                timestamp=time.time(),
            )

    def capture_roi(
        self,
        rect: tuple[int, int, int, int],
        jpeg_quality: int = 80,
    ) -> bytes:
        """Capture and return JPEG bytes for a physical region ``(left, top, right, bottom)``."""
        with self._lock:
            img, (mon_l, mon_t, mon_w, mon_h) = self._grab_pil_image()
            if img is None:
                return _MINIMAL_JPEG_FALLBACK

            l, t, r, b = rect
            x1 = max(0, min(img.width - 1, int(l) - mon_l))
            y1 = max(0, min(img.height - 1, int(t) - mon_t))
            x2 = max(x1 + 1, min(img.width, int(r) - mon_l))
            y2 = max(y1 + 1, min(img.height, int(b) - mon_t))
            cropped = img.crop((x1, y1, x2, y2))
            return self._encode_jpeg(cropped, max_width=0, jpeg_quality=jpeg_quality)

    def capture_roi_norm(
        self,
        norm_x: int,
        norm_y: int,
        box_size: int = 320,
        jpeg_quality: int = 80,
    ) -> bytes:
        """Capture a high-detail ROI centered at normalized ``(norm_x, norm_y)`` (0..999)."""
        mon_l, mon_t, mon_w, mon_h = self._last_monitor_rect
        nx = max(0, min(999, int(norm_x)))
        ny = max(0, min(999, int(norm_y)))
        px = mon_l + int(round((nx / 999.0) * max(mon_w - 1, 1)))
        py = mon_t + int(round((ny / 999.0) * max(mon_h - 1, 1)))
        half = max(16, int(box_size) // 2)
        return self.capture_roi((px - half, py - half, px + half, py + half), jpeg_quality=jpeg_quality)

    def close(self) -> None:
        """Release DXGI / MSS capture handles cleanly."""
        with self._lock:
            if self._closed:
                return
            self._closed = True
            if self._cam is not None:
                try:
                    self._cam.release()
                except Exception:
                    pass
                self._cam = None
            if self._mss is not None:
                try:
                    self._mss.close()
                except Exception:
                    pass
                self._mss = None


__all__ = [
    "MEDIA_RESOLUTION_QUALITIES",
    "MEDIA_RESOLUTION_WIDTHS",
    "SENSITIVE_FIELD_KEYWORDS",
    "SENSITIVE_TITLE_KEYWORDS",
    "ScreenCapturer",
]
