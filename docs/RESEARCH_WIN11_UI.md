# Aether — Windows 11 Liquid Glass, Multi-Cursor Overlay & Native Automation Technical Guide

> **Target Platform:** Windows 11 (22H2 / Build 22621+ primary; Build 22000+ fallback), x64, Python 3.12+  
> **UI Stack:** PySide6 (Qt6) + Pure `ctypes` Win32/DWM/Input/Hooks + `dxcam` + `comtypes` UIA  
> **License Profile:** 100% Free & Permissive Open-Source (LGPLv3 / MIT / ISC / SIL OFL)

---

## 0. Recommended Free Package Stack

| Layer | Recommended Package | Fallback / Alt | License | Why |
| :--- | :--- | :--- | :--- | :--- |
| **UI & Rendering** | `PySide6>=6.7` (`QtWidgets`, `QtGui`, `QtSvg`) | — | LGPLv3 | Native Qt6 HiDPI, 60fps `QPainter`, zero-cost distribution |
| **DWM / Win32 / Input / Hooks** | Python stdlib `ctypes` (`dwmapi`, `user32`, `shcore`) | — | PSF | Zero native bloat, exact 64-bit structs, full control over `LLMHF_INJECTED` & `dwExtraInfo` |
| **Screen Capture** | `dxcam>=0.0.5` (`backend="dxgi"` + `processor_backend="numpy"`) | `dxcam(backend="winrt")` or `mss` | MIT | ~4.2 ms/frame (239 FPS), official CPython 3.10–3.14 wheels w/ Cython kernels, free hardware frame-change detection |
| **UI Automation (Zero-Token)** | `comtypes>=1.4.8` (direct `UIAutomationCore.dll` + `IUIAutomationCacheRequest`) | `uiautomation` (yinkaisheng) | MIT / Apache-2.0 | 12–35 ms single-IPC batched tree extraction vs. 400–1,500 ms in `pywinauto` |
| **Frame Diffing** | `numpy>=1.26` | — | BSD-3 | <2 ms vectorized dirty-region diffing before vision model calls |
| **Icons (SVG)** | **Lucide Icons** + **Fluent UI System Icons** | Tabler Icons | ISC / MIT | Clean 24×24 outline vectors + native Win11 Fluent glyphs, rendered via `QSvgRenderer` |
| **Typography** | **Segoe UI Variable** (OS built-in) + **Cascadia Mono** | **Inter v4** (OFL) | Win11 built-in / SIL OFL | Native ClearType optical sizing with zero bundle size |

```bash
pip install PySide6 dxcam comtypes numpy mss
```

---

## 1. Windows 11 Liquid Translucent Glass Effects in PySide6

### 1.1 Exact Win32 DWM Constants & `ctypes` Structures

#### Official Windows 11 22H2+ API: `DwmSetWindowAttribute` (`dwmapi.dll`)

| Constant | Value | Type (`pvAttribute`) | Min Build | Purpose |
| :--- | :--- | :--- | :--- | :--- |
| `DWMWA_USE_IMMERSIVE_DARK_MODE` | `20` | `BOOL` (`c_int(1)`) | 19041 / 22000 | Forces dark backdrop luminance & shadow tone |
| `DWMWA_WINDOW_CORNER_PREFERENCE` | `33` | `DWM_WINDOW_CORNER_PREFERENCE` | 22000 | Native GPU-clipped rounded corners + drop shadow |
| `DWMWA_BORDER_COLOR` | `34` | `COLORREF` (`0x00BBGGRR`) | 22000 | Custom 1px DWM rim, or `0xFFFFFFFE` (`DWMWA_COLOR_NONE`) to hide |
| `DWMWA_CAPTION_COLOR` | `35` | `COLORREF` (`0x00BBGGRR`) | 22000 | Caption color override |
| `DWMWA_SYSTEMBACKDROP_TYPE` | `38` | `DWM_SYSTEMBACKDROP_TYPE` | **22621** (22H2) | Official hardware-accelerated Mica / Desktop Acrylic |

**Enumerations (verified against `dwmapi.h`):**

```python
# DWM_SYSTEMBACKDROP_TYPE (for DWMWA_SYSTEMBACKDROP_TYPE = 38)
DWMSBT_AUTO = 0            # System heuristic (usually title bar only)
DWMSBT_NONE = 1            # Disable backdrop
DWMSBT_MAINWINDOW = 2      # Mica (wallpaper-sampled, ultra-low GPU; use for Settings/Inspector)
DWMSBT_TRANSIENTWINDOW = 3 # Desktop Acrylic (live frosted blur behind window; use for Dock & Spotlight)
DWMSBT_TABBEDWINDOW = 4    # Mica Alt (deeper contrast tabbed surface)

# DWM_WINDOW_CORNER_PREFERENCE (for DWMWA_WINDOW_CORNER_PREFERENCE = 33)
DWMWCP_DEFAULT = 0
DWMWCP_DONOTROUND = 1
DWMWCP_ROUND = 2           # Standard 8px Win11 radius
DWMWCP_ROUNDSMALL = 3      # Compact 4px radius

# DWMWA_BORDER_COLOR special sentinel
DWMWA_COLOR_NONE = 0xFFFFFFFE
DWMWA_COLOR_DEFAULT = 0xFFFFFFFF
```

#### Custom-Tint / Legacy Fallback API: `SetWindowCompositionAttribute` (`user32.dll`)

Undocumented `user32.dll` export that enables custom `0xAABBGGRR` acrylic tinting on arbitrary frameless widgets (and Windows 11 Build 22000 where `DWMWA_SYSTEMBACKDROP_TYPE` is unavailable):

```python
import ctypes
from ctypes import wintypes

WCA_ACCENT_POLICY = 19

ACCENT_DISABLED = 0
ACCENT_ENABLE_GRADIENT = 1
ACCENT_ENABLE_TRANSPARENTGRADIENT = 2
ACCENT_ENABLE_BLURBEHIND = 3           # Classic Gaussian blur (zero tint control)
ACCENT_ENABLE_ACRYLICBLURBEHIND = 4    # Real Acrylic blur + custom ABGR GradientColor
ACCENT_ENABLE_HOSTBACKDROP = 5

class MARGINS(ctypes.Structure):
    _fields_ = [
        ("cxLeftWidth", ctypes.c_int),
        ("cxRightWidth", ctypes.c_int),
        ("cyTopHeight", ctypes.c_int),
        ("cyBottomHeight", ctypes.c_int),
    ]

class ACCENT_POLICY(ctypes.Structure):
    _fields_ = [
        ("AccentState", ctypes.c_int),
        ("AccentFlags", ctypes.c_int),     # Use 2 to apply GradientColor fill
        ("GradientColor", ctypes.c_uint32), # Little-endian 0xAABBGGRR (NOT RGBA!)
        ("AnimationId", ctypes.c_int),
    ]

class WINDOWCOMPOSITIONATTRIBDATA(ctypes.Structure):
    _fields_ = [
        ("Attribute", ctypes.c_int),
        ("Data", ctypes.c_void_p),
        ("SizeOfData", ctypes.c_size_t),
    ]
```

> **CRITICAL COMPARISON — When to use which API:**
> - **Prefer `DWMWA_SYSTEMBACKDROP_TYPE = 3` (Desktop Acrylic)** on Windows 11 22H2+ (Build 22621+) for the **Spotlight Command Bar** and **Right-Side Floating Dock**: zero drag/resize lag, automatic battery-saver/transparency-settings respect, native rounded corners + crisp DWM shadow, and zero `SetWindowCompositionAttribute` clipping artifacts.
> - **Use `SetWindowCompositionAttribute(ACCENT_ENABLE_ACRYLICBLURBEHIND = 4)`** only as a fallback on Build 22000 or when a custom dark tint opacity beyond DWM's dark acrylic preset is required. **Warning:** `ACCENT_ENABLE_ACRYLICBLURBEHIND` suffers from severe drag/resize lag on Windows 10/11 due to DWM compositor stalls — if a window using it is draggable, temporarily switch to `ACCENT_ENABLE_BLURBEHIND` or disable blur on `WM_ENTERSIZEMOVE` and restore on `WM_EXITSIZEMOVE`.

---

### 1.2 The Critical PySide6 + DWM Architecture Rule (Zero Black Artifacts & `WDA` Compatibility)

**Never set `Qt.WidgetAttribute.WA_TranslucentBackground` on a window that uses `DWMWA_SYSTEMBACKDROP_TYPE` or `SetWindowDisplayAffinity(WDA_EXCLUDEFROMCAPTURE)`.**

Why? On Windows, `Qt.WA_TranslucentBackground` causes Qt's Windows platform plugin (`qwindowswindow.cpp`) to attach `WS_EX_LAYERED` and render through **`UpdateLayeredWindow`**. That breaks **both** core Aether features:
1. `DWMWA_SYSTEMBACKDROP_TYPE` is ignored or renders a solid black/opaque box behind `UpdateLayeredWindow` surfaces.
2. `SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE)` **fails with `FALSE` and `GetLastError() == 8` (`ERROR_NOT_ENOUGH_MEMORY`)** — a documented Windows design constraint for `UpdateLayeredWindow` layered windows (confirmed by Microsoft Composition engineers and Qt6/PySide6 bug reports).

#### The Verified Windows 11 Solution: Sheet-of-Glass (`DwmExtendFrameIntoClientArea`) + `WA_NoSystemBackground`

Extend the DWM composition frame across the entire client area with `MARGINS(-1, -1, -1, -1)`, disable Qt's opaque background fill via `Qt.WA_NoSystemBackground`, and clear each frame's alpha channel to `0` using `QPainter.CompositionMode_Clear` before painting your glass rim, noise, and UI controls:

```python
import ctypes
import sys
from ctypes import wintypes
from PySide6.QtCore import Qt, QRectF
from PySide6.QtGui import (
    QColor, QImage, QLinearGradient, QPainter, QPainterPath, QPen, QPixmap
)
from PySide6.QtWidgets import QWidget

dwmapi = ctypes.WinDLL("dwmapi", use_last_error=True)
user32 = ctypes.WinDLL("user32", use_last_error=True)

# Function signatures (explicit argtypes prevent 64-bit HWND truncation)
dwmapi.DwmSetWindowAttribute.argtypes = [
    wintypes.HWND, wintypes.DWORD, ctypes.c_void_p, wintypes.DWORD
]
dwmapi.DwmSetWindowAttribute.restype = ctypes.c_long  # HRESULT

dwmapi.DwmExtendFrameIntoClientArea.argtypes = [
    wintypes.HWND, ctypes.POINTER(MARGINS)
]
dwmapi.DwmExtendFrameIntoClientArea.restype = ctypes.c_long

_SetWindowCompositionAttribute = user32.SetWindowCompositionAttribute
_SetWindowCompositionAttribute.argtypes = [
    wintypes.HWND, ctypes.POINTER(WINDOWCOMPOSITIONATTRIBDATA)
]
_SetWindowCompositionAttribute.restype = wintypes.BOOL


def apply_win11_liquid_glass(
    hwnd: int,
    backdrop: int = 3,          # 3 = Desktop Acrylic, 2 = Mica, 4 = Mica Alt
    corner_pref: int = 2,       # 2 = DWMWCP_ROUND, 3 = DWMWCP_ROUNDSMALL
    dark_mode: bool = True,
    hide_dwm_border: bool = True,
    fallback_abgr: int = 0xCC101114,  # ~80% alpha #141110 in ABGR
) -> bool:
    """Apply native Win11 DWM backdrop blur without WA_TranslucentBackground."""
    # 1. Extend DWM glass into full client area (enables alpha=0 passthrough to DWM)
    margins = MARGINS(-1, -1, -1, -1)
    dwmapi.DwmExtendFrameIntoClientArea(hwnd, ctypes.byref(margins))

    # 2. Dark mode luminance
    dark = ctypes.c_int(1 if dark_mode else 0)
    dwmapi.DwmSetWindowAttribute(hwnd, 20, ctypes.byref(dark), ctypes.sizeof(dark))

    # 3. Native GPU rounded corners + soft elevation shadow
    corner = ctypes.c_int(corner_pref)
    dwmapi.DwmSetWindowAttribute(hwnd, 33, ctypes.byref(corner), ctypes.sizeof(corner))

    # 4. Suppress default gray 1px Win11 border so QPainter draws the specular glass rim
    if hide_dwm_border:
        no_border = ctypes.c_uint32(0xFFFFFFFE)  # DWMWA_COLOR_NONE
        dwmapi.DwmSetWindowAttribute(
            hwnd, 34, ctypes.byref(no_border), ctypes.sizeof(no_border)
        )

    # 5. Try official Win11 22H2+ DWMWA_SYSTEMBACKDROP_TYPE (38)
    sb = ctypes.c_int(backdrop)
    hr = dwmapi.DwmSetWindowAttribute(hwnd, 38, ctypes.byref(sb), ctypes.sizeof(sb))
    if hr == 0:  # S_OK
        return True

    # 6. Fallback for Win11 21H2 (Build 22000): SetWindowCompositionAttribute
    policy = ACCENT_POLICY(
        AccentState=ACCENT_ENABLE_ACRYLICBLURBEHIND,
        AccentFlags=2,
        GradientColor=fallback_abgr,
        AnimationId=0,
    )
    data = WINDOWCOMPOSITIONATTRIBDATA(
        Attribute=WCA_ACCENT_POLICY,
        Data=ctypes.cast(ctypes.byref(policy), ctypes.c_void_p),
        SizeOfData=ctypes.sizeof(policy),
    )
    return bool(_SetWindowCompositionAttribute(hwnd, ctypes.byref(data)))
```

### 1.3 PySide6 Liquid-Glass Painter (Specular Rim + Caustic Highlight + Cached Micro-Noise)

To achieve a tactile "liquid obsidian glass" look at a locked 60fps without flicker or CPU spikes:
- **Pre-generate a 128×128 tileable monochrome noise `QPixmap` once at startup** (cost: <1 ms once; per-frame tile draw cost: <0.1 ms).
- **Clear to alpha=0 first** with `QPainter.CompositionMode_Clear` so DWM Acrylic shows through cleanly without ghost trails between animated frames.
- **Layer order (bottom → top):**
  1. `CompositionMode_Clear` (exposes live DWM Acrylic backdrop)
  2. Deep obsidian glass tint (`rgba(14, 15, 20, 148)` ≈ 58% alpha)
  3. Subtle top-edge caustic refraction wash (`rgba(255, 255, 255, 24)` → transparent over top 28% of height)
  4. Tiled micro-noise texture at `3%` opacity (`painter.setOpacity(0.03)`)
  5. 1px diagonal specular rim gradient (`rgba(255, 255, 255, 56)` top-left → `rgba(255, 255, 255, 10)` mid → `rgba(255, 255, 255, 28)` bottom-right)

```python
import numpy as np

def make_glass_noise_tile(size: int = 128, seed: int = 42) -> QPixmap:
    """Create a cached monochrome luminance grain tile (call once at startup)."""
    rng = np.random.default_rng(seed)
    grain = rng.integers(0, 256, size=(size, size), dtype=np.uint8)
    rgba = np.empty((size, size, 4), dtype=np.uint8)
    rgba[..., 0] = grain
    rgba[..., 1] = grain
    rgba[..., 2] = grain
    rgba[..., 3] = 255
    img = QImage(rgba.data, size, size, size * 4, QImage.Format.Format_RGBA8888)
    return QPixmap.fromImage(img.copy())


class LiquidGlassPanel(QWidget):
    """Frameless Win11 liquid-glass base widget (Spotlight Bar / Floating Dock)."""

    def __init__(self, radius: float = 16.0, backdrop: int = 3, parent=None):
        super().__init__(parent)
        self._radius = radius
        self._backdrop = backdrop
        self._noise = make_glass_noise_tile()
        self._glass_applied = False

        # CRITICAL: Use WA_NoSystemBackground, NOT WA_TranslucentBackground
        self.setWindowFlags(
            Qt.WindowType.FramelessWindowHint
            | Qt.WindowType.WindowStaysOnTopHint
            | Qt.WindowType.Tool
        )
        self.setAttribute(Qt.WidgetAttribute.WA_NoSystemBackground, True)
        self.setAttribute(Qt.WidgetAttribute.WA_OpaquePaintEvent, False)

    def showEvent(self, event) -> None:
        super().showEvent(event)
        if not self._glass_applied and sys.platform == "win32":
            hwnd = int(self.winId())
            apply_win11_liquid_glass(hwnd, backdrop=self._backdrop, corner_pref=2)
            self._glass_applied = True

    def paintEvent(self, event) -> None:
        p = QPainter(self)
        p.setRenderHint(QPainter.RenderHint.Antialiasing, True)
        rect = QRectF(self.rect())

        # 1. Clear backing store to alpha=0 so DWM Acrylic composites cleanly
        p.setCompositionMode(QPainter.CompositionMode.CompositionMode_Clear)
        p.fillRect(rect, Qt.GlobalColor.transparent)
        p.setCompositionMode(QPainter.CompositionMode.CompositionMode_SourceOver)

        clip = QPainterPath()
        clip.addRoundedRect(rect.adjusted(0.5, 0.5, -0.5, -0.5), self._radius, self._radius)
        p.setClipPath(clip)

        # 2. Obsidian glass tint wash over live DWM blur
        p.fillPath(clip, QColor(14, 15, 20, 148))

        # 3. Top-edge caustic refraction sheen
        sheen = QLinearGradient(0, 0, 0, rect.height() * 0.35)
        sheen.setColorAt(0.0, QColor(255, 255, 255, 24))
        sheen.setColorAt(1.0, QColor(255, 255, 255, 0))
        p.fillRect(rect, sheen)

        # 4. Subtle frosted grain
        p.save()
        p.setOpacity(0.03)
        p.drawTiledPixmap(self.rect(), self._noise)
        p.restore()

        # 5. Liquid-glass 1px specular rim gradient
        p.setClipping(False)
        rim = QLinearGradient(0, 0, rect.width(), rect.height())
        rim.setColorAt(0.00, QColor(255, 255, 255, 58))
        rim.setColorAt(0.35, QColor(255, 255, 255, 14))
        rim.setColorAt(0.75, QColor(255, 255, 255, 10))
        rim.setColorAt(1.00, QColor(255, 255, 255, 32))
        p.setPen(QPen(rim, 1.0))
        p.setBrush(Qt.BrushStyle.NoBrush)
        p.drawPath(clip)
```

---

## 2. Full-Screen Click-Through Multi-Cursor Overlay & Right-Side Resting Dock

### 2.1 Exact Win32 Extended Styles & Capture Exclusion (`WDA_EXCLUDEFROMCAPTURE`)

| Constant | Hex Value | Role |
| :--- | :--- | :--- |
| `GWL_EXSTYLE` | `-20` | Index for `GetWindowLongPtrW` / `SetWindowLongPtrW` |
| `WS_EX_TOPMOST` | `0x00000008` | Always above normal windows |
| `WS_EX_TRANSPARENT` | `0x00000020` | Mouse/hit-test click-through (for full-screen cursor overlay) |
| `WS_EX_TOOLWINDOW` | `0x00000080` | Hides window from Taskbar and `Alt+Tab` switcher |
| `WS_EX_LAYERED` | `0x00080000` | Layered window (**omit** on DWM-extended `WDA_EXCLUDEFROMCAPTURE` windows; use only with `LWA_COLORKEY` fallback) |
| `WS_EX_NOACTIVATE` | `0x08000000` | Prevents foreground focus theft on show or click (critical for Dock & Overlay!) |
| `WDA_NONE` | `0x00000000` | Normal capture visibility |
| `WDA_MONITOR` | `0x00000001` | Appears as black rectangle in captures (avoid for AI agents!) |
| `WDA_EXCLUDEFROMCAPTURE` | `0x00000011` | **Window is completely omitted from screenshots/recordings; desktop underneath shows through cleanly** (Win10 2004 / Build 19041+ & all Win11) |

#### Capture-Exclusion Verification Across Backends

| Screen Capture Path | Honors `WDA_EXCLUDEFROMCAPTURE` (`0x11`)? | Result in Captured Frame |
| :--- | :--- | :--- |
| **DXGI Desktop Duplication (`dxcam` `backend="dxgi"`)** | **Yes** (DWM compositor removes excluded surfaces) | Clean underlying desktop, zero cursors/dock, zero black box |
| **Windows Graphics Capture (`dxcam` `winrt` / `windows-capture`)** | **Yes** | Clean underlying desktop |
| **GDI `BitBlt` (`mss`)** | **Yes** (Win10 2004+ / Win11 DWM) | Clean underlying desktop |

#### Production Helper: Applying Click-Through, No-Activate & Capture Exclusion

Always use `GetWindowLongPtrW` / `SetWindowLongPtrW` (64-bit safe, NOT `GetWindowLongW`), and call `SetWindowDisplayAffinity` **after** `widget.show()` so the top-level HWND is realized:

```python
import ctypes
from ctypes import wintypes

user32 = ctypes.WinDLL("user32", use_last_error=True)

GWL_EXSTYLE = -20
WS_EX_TOPMOST = 0x00000008
WS_EX_TRANSPARENT = 0x00000020
WS_EX_TOOLWINDOW = 0x00000080
WS_EX_LAYERED = 0x00080000
WS_EX_NOACTIVATE = 0x08000000

SWP_NOSIZE = 0x0001
SWP_NOMOVE = 0x0002
SWP_NOACTIVATE = 0x0010
SWP_FRAMECHANGED = 0x0020
HWND_TOPMOST = wintypes.HWND(-1)

WDA_NONE = 0x00000000
WDA_EXCLUDEFROMCAPTURE = 0x00000011

user32.GetWindowLongPtrW.argtypes = [wintypes.HWND, ctypes.c_int]
user32.GetWindowLongPtrW.restype = ctypes.c_ssize_t

user32.SetWindowLongPtrW.argtypes = [wintypes.HWND, ctypes.c_int, ctypes.c_ssize_t]
user32.SetWindowLongPtrW.restype = ctypes.c_ssize_t

user32.SetWindowPos.argtypes = [
    wintypes.HWND, wintypes.HWND, ctypes.c_int, ctypes.c_int,
    ctypes.c_int, ctypes.c_int, wintypes.UINT
]
user32.SetWindowPos.restype = wintypes.BOOL

user32.SetWindowDisplayAffinity.argtypes = [wintypes.HWND, wintypes.DWORD]
user32.SetWindowDisplayAffinity.restype = wintypes.BOOL


def configure_overlay_window(hwnd: int, click_through: bool = True) -> bool:
    """
    Configure a top-level PySide6 window (AFTER .show()) as:
    - Topmost, ToolWindow (no taskbar/Alt+Tab), NoActivate (never steals focus)
    - Click-through if click_through=True
    - Invisible to all screen capture APIs via WDA_EXCLUDEFROMCAPTURE
    NOTE: Window must use DwmExtendFrameIntoClientArea + WA_NoSystemBackground
          (NOT WA_TranslucentBackground / UpdateLayeredWindow), otherwise
          SetWindowDisplayAffinity fails with ERROR_NOT_ENOUGH_MEMORY (8).
    """
    ex_style = user32.GetWindowLongPtrW(hwnd, GWL_EXSTYLE)
    ex_style |= WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE
    if click_through:
        ex_style |= WS_EX_TRANSPARENT
    # Ensure WS_EX_LAYERED is NOT left set if using DWM sheet-of-glass path
    ex_style &= ~WS_EX_LAYERED

    user32.SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex_style)
    user32.SetWindowPos(
        hwnd, HWND_TOPMOST, 0, 0, 0, 0,
        SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_FRAMECHANGED,
    )

    ok = bool(user32.SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE))
    if not ok:
        err = ctypes.get_last_error()
        # err == 8 (ERROR_NOT_ENOUGH_MEMORY) indicates UpdateLayeredWindow conflict
        raise OSError(err, f"SetWindowDisplayAffinity(0x11) failed (Win32 error {err})")
    return True
```

> **Right-Side Dock Focus Rule:** For the interactive **Right-Side Resting Dock**, call `configure_overlay_window(hwnd, click_through=False)` so it accepts pointer hover and clicks to expand/pause/abort, while `WS_EX_NOACTIVATE` + `Qt.WindowDoesNotAcceptFocus` keeps the user's active target app focused! (Only the **Spotlight Command Bar** accepts keyboard focus when summoned via `Alt+Space`.)
>
> **Fallback Path (if a driver/software compositor rejects DWM transparency):** Use `WS_EX_LAYERED` + `SetLayeredWindowAttributes(hwnd, 0x00010101, 255, LWA_COLORKEY)` (System-Redirected layered mode, NOT `UpdateLayeredWindow`) and paint background `#010101` — `WDA_EXCLUDEFROMCAPTURE` succeeds in System-Redirected mode, though curved cursor edges lose anti-aliased alpha against the desktop.

---

### 2.2 Multi-Monitor & Per-Monitor DPI v2 Architecture

1. **Declare DPI Awareness Before `QApplication`:**
   ```python
   # Call as the VERY FIRST line in main.py before importing/creating QApplication
   DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2 = ctypes.c_void_p(-4)
   user32.SetProcessDpiAwarenessContext.argtypes = [ctypes.c_void_p]
   user32.SetProcessDpiAwarenessContext.restype = wintypes.BOOL
   user32.SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2)

   # In PySide6, before QApplication(sys.argv):
   QGuiApplication.setHighDpiScaleFactorRoundingPolicy(
       Qt.HighDpiScaleFactorRoundingPolicy.PassThrough
   )
   ```
2. **Spawn One Overlay Instance Per `QScreen` (Critical Multi-Monitor Win11 Rule):**
   - **Never** span a single full-screen `QWidget` across a mixed-DPI virtual desktop (e.g., 4K 150% primary + 1080p 100% secondary). Windows 11 DWM binds one DPI context per HWND, causing blurry bitmap scaling and misaligned coordinates on secondary monitors.
   - Instead, create one lightweight `CursorOverlayWindow(screen)` per `QGuiApplication.screens()`, subscribe to `screenAdded` / `screenRemoved` / `geometryChanged`, and map physical desktop coordinates `(px, py)` directly into each monitor's local logical coords:
     ```python
     # Convert physical screen pixel (px, py) to Qt logical coordinates on target screen
     dpr = screen.devicePixelRatio()
     geo = screen.geometry()  # logical origin in Qt virtual space
     # Prefer Win32 GetMonitorInfoW physical rect for 100% exact mapping across mixed DPI:
     local_x = (px - mon_phys_left) / dpr
     local_y = (py - mon_phys_top) / dpr
     ```

---

### 2.3 60fps Multi-Cursor Flight Physics & Easing Math

Aether's signature feel comes from **two-phase motion**:
1. **Flight Phase (Cubic Bézier Arc + Quintic Pacing):** Cursors launch horizontally *out* of the right-side glass dock along graceful bowed arcs (distinct curvature signs per cursor ID so parallel agents fan out cleanly without colliding).
2. **Arrival / Magnetic Settle Phase (Exact Closed-Form Critically Damped Spring):** Unconditionally stable for any frame `dt`, zero overshoot on target lock-on, and buttery velocity continuity when a target updates mid-flight.

#### Mathematical Specification

- **Distance-adaptive flight duration:**
  $$T = \operatorname{clamp}\big(0.22 + 0.00018 \cdot \|P_3 - P_0\|,\; 0.24,\; 0.55\big)\text{ s}$$
- **Arc control points ($P_0 \to P_3$):**
  - Let $\mathbf{d} = P_3 - P_0$, $L = \|\mathbf{d}\|$, unit perpendicular $\mathbf{n} = (-d_y / L,\; d_x / L)$.
  - Bow height $h = \kappa \cdot \min(L, 700)$ where $\kappa \in \{\pm 0.14, \pm 0.20, \pm 0.25\}$ is assigned per cursor lane.
  - When launching from the right-side dock, bias $P_1 = P_0 + (-0.28 L,\, 0) + 0.45 h\,\mathbf{n}$ so cursors glide cleanly out of the vertical glass pill; otherwise $P_1 = P_0 + 0.30\,\mathbf{d} + h\,\mathbf{n}$.
  - $P_2 = P_0 + 0.72\,\mathbf{d} + 0.65 h\,\mathbf{n}$.
- **Quintic smootherstep timing ($u = \text{clamp}(t / T, 0, 1)$):**
  $$s(u) = u^3 (u (6u - 15) + 10)$$
- **Closed-form critically damped spring** (settling to target $x^*$ with angular frequency $\omega = 22\text{ rad/s}$, 99% settle in $\approx 210\text{ ms}$):
  $$e = e^{-\omega \Delta t}, \quad \delta = x - x^*$$
  $$x_{\text{next}} = x^* + e\big[\delta(1 + \omega\Delta t) + v\Delta t\big]$$
  $$v_{\text{next}} = e\big[v(1 - \omega\Delta t) - \omega^2 \delta \Delta t\big]$$

#### Ready-to-Use Python Physics Engine

```python
import math
from dataclasses import dataclass

@dataclass
class CursorAgentVisual:
    agent_id: str
    color_hex: str
    dock_x: float
    dock_y: float
    lane_curvature: float = 0.16  # Alternate +0.16, -0.16, +0.22, -0.22 per agent

    # Live state
    x: float = 0.0
    y: float = 0.0
    vx: float = 0.0
    vy: float = 0.0
    tilt_deg: float = 0.0
    state: str = "docked"         # "docked" | "flying" | "settling" | "returning"

    # Bezier flight params
    p0: tuple[float, float] = (0.0, 0.0)
    p1: tuple[float, float] = (0.0, 0.0)
    p2: tuple[float, float] = (0.0, 0.0)
    p3: tuple[float, float] = (0.0, 0.0)
    flight_t: float = 0.0
    flight_dur: float = 0.35

    # Click ripple (0..1 progress, -1 = inactive)
    ripple_t: float = -1.0
    idle_timer: float = 0.0

    def fly_to(self, tx: float, ty: float, from_dock: bool = False) -> None:
        dx, dy = tx - self.x, ty - self.y
        dist = math.hypot(dx, dy)
        if dist < 4.0:
            self.p3 = (tx, ty)
            self.state = "settling"
            return

        nx, ny = -dy / dist, dx / dist
        bow = self.lane_curvature * min(dist, 700.0)
        self.p0 = (self.x, self.y)
        if from_dock:
            # Launch tangentially leftward out of the right-side glass dock
            self.p1 = (self.x - min(dist * 0.30, 160.0), self.y + bow * 0.45)
        else:
            self.p1 = (self.x + dx * 0.30 + nx * bow, self.y + dy * 0.30 + ny * bow)
        self.p2 = (self.x + dx * 0.72 + nx * bow * 0.65, self.y + dy * 0.72 + ny * bow * 0.65)
        self.p3 = (tx, ty)
        self.flight_t = 0.0
        self.flight_dur = max(0.24, min(0.55, 0.22 + 0.00018 * dist))
        self.idle_timer = 0.0
        self.state = "flying"

    def return_to_dock(self) -> None:
        self.fly_to(self.dock_x, self.dock_y, from_dock=False)
        self.state = "returning"

    def trigger_click_ripple(self) -> None:
        self.ripple_t = 0.0

    def step(self, dt: float) -> None:
        dt = min(dt, 0.05)  # Clamp spikes during alt-tab / stall
        prev_x, prev_y = self.x, self.y

        if self.state in ("flying", "returning"):
            self.flight_t += dt
            u = min(1.0, self.flight_t / self.flight_dur)
            # Quintic smootherstep for silky acceleration/deceleration
            s = u * u * u * (u * (6.0 * u - 15.0) + 10.0)
            omt = 1.0 - s
            x = (omt**3)*self.p0[0] + 3*(omt**2)*s*self.p1[0] + 3*omt*(s**2)*self.p2[0] + (s**3)*self.p3[0]
            y = (omt**3)*self.p0[1] + 3*(omt**2)*s*self.p1[1] + 3*omt*(s**2)*self.p2[1] + (s**3)*self.p3[1]
            self.vx = (x - prev_x) / max(dt, 1e-4)
            self.vy = (y - prev_y) / max(dt, 1e-4)
            self.x, self.y = x, y
            if u >= 1.0:
                self.state = "docked" if self.state == "returning" else "settling"

        elif self.state == "settling":
            # Exact closed-form critically damped spring (omega = 22 rad/s)
            omega = 22.0
            e = math.exp(-omega * dt)
            for axis in ("x", "y"):
                pos = getattr(self, axis)
                vel = getattr(self, f"v{axis}")
                tgt = self.p3[0 if axis == "x" else 1]
                delta = pos - tgt
                new_pos = tgt + e * (delta * (1.0 + omega * dt) + vel * dt)
                new_vel = e * (vel * (1.0 - omega * dt) - (omega * omega) * delta * dt)
                setattr(self, axis, new_pos)
                setattr(self, f"v{axis}", new_vel)

            self.idle_timer += dt
            if self.idle_timer >= 1.8:  # Smooth idle return to right-side dock
                self.return_to_dock()

        # Velocity-coupled tilt with exponential smoothing
        target_tilt = max(-14.0, min(14.0, self.vx * 0.008))
        self.tilt_deg += (target_tilt - self.tilt_deg) * (1.0 - math.exp(-16.0 * dt))

        # Click ripple progression (280ms duration)
        if self.ripple_t >= 0.0:
            self.ripple_t += dt / 0.28
            if self.ripple_t >= 1.0:
                self.ripple_t = -1.0
```

> **60fps Timer Hygiene:** Drive the overlay with a single `QTimer` configured with `Qt.TimerType.PreciseTimer` at `16 ms` (`62.5 Hz`) paired with `QElapsedTimer` (`nsecsElapsed() * 1e-9`) for true frame delta `dt`. Pause the timer completely whenever all cursors are `"docked"` and no ripple is active → **0.0% idle CPU/GPU usage**.

---

## 3. Ultra-Fast Windows 11 Screen Capture, UI Automation & Input Control

### 3.1 Screen Capture Comparison (<15 ms Budget)

| Library / Backend | Underlying Win32 API | Latency (1080p) | Throughput | `WDA_EXCLUDEFROMCAPTURE` | Yellow Border? | Pros / Caveats |
| :--- | :--- | :--- | :--- | :--- | :--- | :--- |
| **`dxcam` (`backend="dxgi"`)** *(Primary)* | DXGI Desktop Duplication | **~4.2 ms** | 239 FPS | Yes | **No** | Official Win wheels (CPython 3.10–3.14); compiled Cython `numpy` processor (no OpenCV required); `grab(new_frame_only=True)` returns `None` immediately when desktop hasn't changed! Fails under RDP/UAC secure desktop. |
| **`dxcam` (`backend="winrt"`)** / **`windows-capture`** | Windows.Graphics.Capture (WGC) | **~5–8 ms** | 120–180 FPS | Yes | Suppressible on Win11 22H2+ (`IsBorderRequired=False`) | Supports per-HWND capture even if occluded; great fallback if DXGI device lost on laptop hybrid GPU (Optimus). |
| **`mss`** *(Fallback)* | GDI `BitBlt` + `GetDIBits` | **~13–18 ms** | 55–75 FPS | Yes | **No** | Pure CPU/GDI, zero GPU issues, works over RDP and VMs. Slower on 4K displays (~28 ms). |

#### Sub-2ms Capture + Vectorized Frame-Diffing Pipeline

```python
import dxcam
import numpy as np

class FastScreenObserver:
    """DXGI primary capture with automatic mss fallback and <1.5ms NumPy diffing."""

    def __init__(self, output_idx: int = 0):
        self._prev_thumb: np.ndarray | None = None
        self._cam = None
        try:
            # BGRA + numpy backend = leanest path (no OpenCV dependency)
            self._cam = dxcam.create(
                output_idx=output_idx,
                output_color="BGRA",
                backend="dxgi",
                processor_backend="numpy",
            )
        except Exception:
            self._cam = None  # Falls back to mss

    def grab_if_changed(self, diff_threshold: float = 1.8) -> tuple[np.ndarray | None, bool]:
        """Returns (bgra_frame, changed). Skips VLM calls when desktop is static."""
        if self._cam is not None:
            # Hardware dirty check: returns None in <0.5ms if DWM presented no new frame
            frame = self._cam.grab()
            if frame is None:
                return None, False
        else:
            import mss
            with mss.mss() as sct:
                raw = sct.grab(sct.monitors[1])
                frame = np.asarray(raw)  # BGRA

        # Sub-1ms green-channel strided downsample (~320x180 on 1080p)
        thumb = frame[::6, ::6, 1].astype(np.int16)
        if self._prev_thumb is None or thumb.shape != self._prev_thumb.shape:
            self._prev_thumb = thumb
            return frame, True

        mad = float(np.abs(thumb - self._prev_thumb).mean())
        if mad >= diff_threshold:
            self._prev_thumb = thumb
            return frame, True
        return frame, False
```

---

### 3.2 Zero-Token Windows UI Automation (`comtypes` Batched `IUIAutomationCacheRequest`)

| Approach | Typical Extraction Time (Chrome / VS Code / WinUI3) | Dependency Weight | Verdict |
| :--- | :--- | :--- | :--- |
| **Direct `comtypes` + `IUIAutomationCacheRequest`** *(Recommended)* | **12–35 ms** (single batched cross-process COM call) | Tiny (`comtypes>=1.4.8`) | **Best for Aether.** Fetches Name, ControlType, BoundingRectangle, IsEnabled, IsOffscreen, AutomationId, Value in 1 IPC round-trip. |
| **`uiautomation` (yinkaisheng)** | 90–300 ms (uncached property getters per node) | Small | Good optional helper for quick Invoke/Value pattern calls, but too chatty for full-window tree dumps. |
| **`pywinauto` (`backend="uia"`)** | 400–1,500 ms + slow import | Heavy (`pywin32`, etc.) | Built for QA test suites, not sub-50ms AI perception loops. Avoid on hot path. |

#### Exact `comtypes` Batched UIA Extractor (Zero Vision Tokens)

> **COM Threading Rule:** Never invoke UIA directly on the PySide6 GUI thread (causes deadlocks when querying own process or stalled apps). Run UIA inside a dedicated worker thread initialized with `ctypes.oledll.ole32.CoInitializeEx(None, 0x0)` (`COINIT_MULTITHREADED`).

```python
import ctypes
from dataclasses import dataclass
import comtypes
import comtypes.client

# Generate/load UIAutomationClient typelib once (cached in comtypes.gen)
UIAutomationClient = comtypes.client.GetModule("UIAutomationCore.dll")

# Key UIA Property IDs (UIAutomationClient.h)
UIA_BoundingRectanglePropertyId = 30001
UIA_ControlTypePropertyId = 30003
UIA_NamePropertyId = 30005
UIA_IsEnabledPropertyId = 30010
UIA_AutomationIdPropertyId = 30011
UIA_IsOffscreenPropertyId = 30022
UIA_ValueValuePropertyId = 30045

INTERACTIVE_CONTROL_TYPES = {
    50000: "Button",
    50002: "CheckBox",
    50003: "ComboBox",
    50004: "Edit",
    50005: "Hyperlink",
    50007: "ListItem",
    50011: "MenuItem",
    50013: "RadioButton",
    50015: "Slider",
    50019: "TabItem",
    50024: "TreeItem",
    50030: "Document",
}

@dataclass(slots=True)
class UIElementNode:
    idx: int
    role: str
    name: str
    bbox: tuple[int, int, int, int]  # (left, top, right, bottom) physical px
    automation_id: str = ""
    value: str = ""

class FastUIAExtractor:
    """Single-IPC batched UIA tree extractor using CUIAutomation8 + CacheRequest."""

    def __init__(self) -> None:
        # CUIAutomation8 supports ConnectionTimeout / TransactionTimeout on Win11
        self.uia = comtypes.client.CreateObject(
            UIAutomationClient.CUIAutomation8,
            interface=UIAutomationClient.IUIAutomation,
        )
        # Pre-build reusable cache request (eliminates N*7 COM round-trips)
        self.cache_req = self.uia.CreateCacheRequest()
        for prop_id in (
            UIA_BoundingRectanglePropertyId,
            UIA_ControlTypePropertyId,
            UIA_NamePropertyId,
            UIA_IsEnabledPropertyId,
            UIA_AutomationIdPropertyId,
            UIA_IsOffscreenPropertyId,
            UIA_ValueValuePropertyId,
        ):
            self.cache_req.AddProperty(prop_id)
        self.cache_req.TreeScope = UIAutomationClient.TreeScope_Element

        # Filter server-side: only enabled, onscreen controls
        c_enabled = self.uia.CreatePropertyCondition(UIA_IsEnabledPropertyId, True)
        c_onscreen = self.uia.CreatePropertyCondition(UIA_IsOffscreenPropertyId, False)
        self.interactive_cond = self.uia.CreateAndCondition(c_enabled, c_onscreen)

    def extract_foreground(self, max_elements: int = 120) -> list[UIElementNode]:
        hwnd = ctypes.windll.user32.GetForegroundWindow()
        if not hwnd:
            return []
        root = self.uia.ElementFromHandle(hwnd)
        found = root.FindAllBuildCache(
            UIAutomationClient.TreeScope_Subtree,
            self.interactive_cond,
            self.cache_req,
        )
        if not found:
            return []

        nodes: list[UIElementNode] = []
        for i in range(found.Length):
            if len(nodes) >= max_elements:
                break
            el = found.GetElement(i)
            ctype = el.CachedControlType
            role = INTERACTIVE_CONTROL_TYPES.get(ctype)
            if not role:
                continue
            r = el.CachedBoundingRectangle
            w, h = r.right - r.left, r.bottom - r.top
            if w <= 2 or h <= 2:
                continue
            name = (el.CachedName or "").strip()
            auto_id = (el.CachedAutomationId or "").strip()
            if not name and not auto_id and role not in ("Edit", "Document"):
                continue
            val = ""
            try:
                v = el.GetCachedPropertyValue(UIA_ValueValuePropertyId)
                if isinstance(v, str):
                    val = v[:80]
            except Exception:
                pass
            nodes.append(
                UIElementNode(
                    idx=len(nodes) + 1,
                    role=role,
                    name=name[:80],
                    bbox=(int(r.left), int(r.top), int(r.right), int(r.bottom)),
                    automation_id=auto_id[:40],
                    value=val,
                )
            )
        return nodes
```

> **Token Savings:** Serializing `nodes` as compact lines (`#1 Button "Send" (1420,980,1490,1012)`) consumes ~400–800 text tokens and **0 vision tokens**, letting Aether click native Win11, Win32, Electron, and Chromium controls with 1px accuracy before ever invoking a VLM!

---

### 3.3 Win32 Input Injection (`SendInput`) — Exact 64-Bit Structs, Multi-Monitor Math & Unicode

#### Critical 64-Bit `ctypes` Pitfalls Avoided
1. `ULONG_PTR` **must** be `ctypes.c_size_t` (64-bit unsigned on x64 Windows), NEVER `ctypes.c_ulong` (which is 32-bit on Windows LLP64!).
2. `INPUT` **must** include `MOUSEINPUT` inside the union because `MOUSEINPUT` is the largest union member — on x64 Windows, `ctypes.sizeof(INPUT)` **must equal `40` bytes** (`28` bytes on x86), or `SendInput` silently fails!
3. **Magic `dwExtraInfo` Signature:** Tag every Aether synthetic event with `AETHER_EXTRA_INFO = 0xAE74E801` so our low-level hooks can distinguish Aether's own actions with 100% certainty alongside `LLMHF_INJECTED` / `LLKHF_INJECTED`.
4. **Multi-Monitor Virtual Screen Coordinate Math (Zero Off-by-One, Negative Origin Safe):**
   - Query `SM_XVIRTUALSCREEN (76)`, `SM_YVIRTUALSCREEN (77)`, `SM_CXVIRTUALSCREEN (78)`, `SM_CYVIRTUALSCREEN (79)` under `DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2`.
   - Map physical pixel `(px, py)` → normalized `[0, 65535]` using pixel-center rounding:
     ```python
     dx = int(round((px - vx) * 65535.0 / max(vw - 1, 1)))
     dy = int(round((py - vy) * 65535.0 / max(vh - 1, 1)))
     ```
   - Always pass `MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK` (`0x0001 | 0x8000 | 0x4000`).
5. **UIPI Security Note:** `SendInput` cannot inject into elevated (Administrator / UAC) windows from a standard-integrity process — it returns `0` with no `GetLastError`. Detect `sent == 0` and surface a gentle glass toast ("Target app is elevated — click manually or run Aether with UIAccess").

```python
import ctypes
from ctypes import wintypes

user32 = ctypes.WinDLL("user32", use_last_error=True)

INPUT_MOUSE = 0
INPUT_KEYBOARD = 1
INPUT_HARDWARE = 2

MOUSEEVENTF_MOVE = 0x0001
MOUSEEVENTF_LEFTDOWN = 0x0002
MOUSEEVENTF_LEFTUP = 0x0004
MOUSEEVENTF_RIGHTDOWN = 0x0008
MOUSEEVENTF_RIGHTUP = 0x0010
MOUSEEVENTF_WHEEL = 0x0800
MOUSEEVENTF_VIRTUALDESK = 0x4000
MOUSEEVENTF_ABSOLUTE = 0x8000

KEYEVENTF_EXTENDEDKEY = 0x0001
KEYEVENTF_KEYUP = 0x0002
KEYEVENTF_UNICODE = 0x0004
KEYEVENTF_SCANCODE = 0x0008

SM_XVIRTUALSCREEN = 76
SM_YVIRTUALSCREEN = 77
SM_CXVIRTUALSCREEN = 78
SM_CYVIRTUALSCREEN = 79

AETHER_EXTRA_INFO = 0xAE74E801
ULONG_PTR = ctypes.c_size_t  # Exact 64-bit width on x64 Windows

class MOUSEINPUT(ctypes.Structure):
    _fields_ = [
        ("dx", wintypes.LONG),
        ("dy", wintypes.LONG),
        ("mouseData", wintypes.DWORD),
        ("dwFlags", wintypes.DWORD),
        ("time", wintypes.DWORD),
        ("dwExtraInfo", ULONG_PTR),
    ]

class KEYBDINPUT(ctypes.Structure):
    _fields_ = [
        ("wVk", wintypes.WORD),
        ("wScan", wintypes.WORD),
        ("dwFlags", wintypes.DWORD),
        ("time", wintypes.DWORD),
        ("dwExtraInfo", ULONG_PTR),
    ]

class HARDWAREINPUT(ctypes.Structure):
    _fields_ = [
        ("uMsg", wintypes.DWORD),
        ("wParamL", wintypes.WORD),
        ("wParamH", wintypes.WORD),
    ]

class _INPUT_UNION(ctypes.Union):
    _fields_ = [("mi", MOUSEINPUT), ("ki", KEYBDINPUT), ("hi", HARDWAREINPUT)]

class INPUT(ctypes.Structure):
    _anonymous_ = ("u",)
    _fields_ = [("type", wintypes.DWORD), ("u", _INPUT_UNION)]

# Sanity assertion: 40 bytes on 64-bit Windows, 28 on 32-bit
assert ctypes.sizeof(INPUT) == (40 if ctypes.sizeof(ctypes.c_void_p) == 8 else 28)

user32.SendInput.argtypes = [wintypes.UINT, ctypes.POINTER(INPUT), ctypes.c_int]
user32.SendInput.restype = wintypes.UINT


def _to_virtual_abs(px: int, py: int) -> tuple[int, int]:
    vx = user32.GetSystemMetrics(SM_XVIRTUALSCREEN)
    vy = user32.GetSystemMetrics(SM_YVIRTUALSCREEN)
    vw = user32.GetSystemMetrics(SM_CXVIRTUALSCREEN)
    vh = user32.GetSystemMetrics(SM_CYVIRTUALSCREEN)
    dx = max(0, min(65535, int(round((px - vx) * 65535.0 / max(vw - 1, 1)))))
    dy = max(0, min(65535, int(round((py - vy) * 65535.0 / max(vh - 1, 1)))))
    return dx, dy


def send_mouse_click(px: int, py: int, button: str = "left") -> bool:
    dx, dy = _to_virtual_abs(px, py)
    down_flag = MOUSEEVENTF_LEFTDOWN if button == "left" else MOUSEEVENTF_RIGHTDOWN
    up_flag = MOUSEEVENTF_LEFTUP if button == "left" else MOUSEEVENTF_RIGHTUP
    move_flags = MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK

    events = (INPUT * 3)(
        INPUT(type=INPUT_MOUSE, mi=MOUSEINPUT(dx, dy, 0, move_flags, 0, AETHER_EXTRA_INFO)),
        INPUT(type=INPUT_MOUSE, mi=MOUSEINPUT(dx, dy, 0, down_flag, 0, AETHER_EXTRA_INFO)),
        INPUT(type=INPUT_MOUSE, mi=MOUSEINPUT(dx, dy, 0, up_flag, 0, AETHER_EXTRA_INFO)),
    )
    return user32.SendInput(3, events, ctypes.sizeof(INPUT)) == 3


def send_unicode_text(text: str) -> bool:
    """Layout-independent Unicode typing (supports all scripts + emoji via UTF-16LE)."""
    raw = text.encode("utf-16-le")
    units = [int.from_bytes(raw[i:i + 2], "little") for i in range(0, len(raw), 2)]
    events = (INPUT * (len(units) * 2))()
    for i, code_unit in enumerate(units):
        events[2 * i] = INPUT(
            type=INPUT_KEYBOARD,
            ki=KEYBDINPUT(0, code_unit, KEYEVENTF_UNICODE, 0, AETHER_EXTRA_INFO),
        )
        events[2 * i + 1] = INPUT(
            type=INPUT_KEYBOARD,
            ki=KEYBDINPUT(0, code_unit, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP, 0, AETHER_EXTRA_INFO),
        )
    return user32.SendInput(len(events), events, ctypes.sizeof(INPUT)) == len(events)
```

---

### 3.4 Low-Level Hooks (`WH_KEYBOARD_LL` & `WH_MOUSE_LL`) — <15 ms `Esc+Esc` Kill Switch & Physical-Mouse Yield

**Why raw `ctypes` Win32 hooks beat `pynput`:**
- `pynput` wraps every event in Python objects and hides `dwExtraInfo`, creating latency spikes on 1000Hz polling mice.
- Direct `SetWindowsHookExW` lets our hook callback inspect **`LLMHF_INJECTED` (`0x01`)** and **`LLKHF_INJECTED` (`0x10`)** in **<0.1 ms**, separating synthetic AI actions from genuine human takeover instantly.

#### Verified Hook Constants & Bitmasks (`winuser.h`)

| Constant | Value | Struct / Field | Meaning |
| :--- | :--- | :--- | :--- |
| `WH_KEYBOARD_LL` | `13` | `SetWindowsHookExW` | Global low-level keyboard hook (no DLL injection needed) |
| `WH_MOUSE_LL` | `14` | `SetWindowsHookExW` | Global low-level mouse hook (no DLL injection needed) |
| `LLMHF_INJECTED` | `0x00000001` | `MSLLHOOKSTRUCT.flags` (bit 0) | Set if mouse event was injected by `SendInput`/`mouse_event` |
| `LLMHF_LOWER_IL_INJECTED` | `0x00000002` | `MSLLHOOKSTRUCT.flags` (bit 1) | Injected from lower integrity level process |
| `LLKHF_INJECTED` | `0x00000010` | `KBDLLHOOKSTRUCT.flags` (bit 4) | Set if keystroke was injected |
| `LLKHF_LOWER_IL_INJECTED` | `0x00000002` | `KBDLLHOOKSTRUCT.flags` (bit 1) | Injected from lower integrity level |
| `LLKHF_UP` | `0x00000080` | `KBDLLHOOKSTRUCT.flags` (bit 7) | `0` = key press, `1` = key release |
| `WM_KEYDOWN` / `WM_SYSKEYDOWN` | `0x0100` / `0x0104` | `wParam` | Key press message |
| `WM_MOUSEMOVE` | `0x0200` | `wParam` | Cursor movement (`pt` is per-monitor-aware px) |
| `WM_LBUTTONDOWN` / `WM_RBUTTONDOWN` | `0x0201` / `0x0204` | `wParam` | Physical click → immediate yield |
| `VK_ESCAPE` | `0x1B` | `KBDLLHOOKSTRUCT.vkCode` | `Esc` key |

#### Production Safety Guard Daemon (Dedicated Thread, <2 ms Response)

> **CRITICAL WIN32 RULE:** Windows silently unhooks any `WH_*_LL` callback that blocks longer than `LowLevelHooksTimeout` (~200–300 ms). Never emit blocking Qt calls or acquire heavy locks inside the callback — only flip `threading.Event` / call a non-blocking queue or `QMetaObject.invokeMethod(..., Qt.QueuedConnection)`, and **store strong references to both `WINFUNCTYPE` callbacks** on `self` to prevent Python GC crashes!

```python
import ctypes
import math
import threading
import time
from ctypes import wintypes

user32 = ctypes.WinDLL("user32", use_last_error=True)

WH_KEYBOARD_LL = 13
WH_MOUSE_LL = 14
WM_KEYDOWN = 0x0100
WM_SYSKEYDOWN = 0x0104
WM_MOUSEMOVE = 0x0200
WM_LBUTTONDOWN = 0x0201
WM_RBUTTONDOWN = 0x0204
WM_QUIT = 0x0012
VK_ESCAPE = 0x1B

LLMHF_INJECTED = 0x00000001
LLKHF_INJECTED = 0x00000010
LLKHF_UP = 0x00000080

ULONG_PTR = ctypes.c_size_t
LRESULT = ctypes.c_ssize_t

class MSLLHOOKSTRUCT(ctypes.Structure):
    _fields_ = [
        ("pt", wintypes.POINT),
        ("mouseData", wintypes.DWORD),
        ("flags", wintypes.DWORD),
        ("time", wintypes.DWORD),
        ("dwExtraInfo", ULONG_PTR),
    ]

class KBDLLHOOKSTRUCT(ctypes.Structure):
    _fields_ = [
        ("vkCode", wintypes.DWORD),
        ("scanCode", wintypes.DWORD),
        ("flags", wintypes.DWORD),
        ("time", wintypes.DWORD),
        ("dwExtraInfo", ULONG_PTR),
    ]

HOOKPROC = ctypes.WINFUNCTYPE(LRESULT, ctypes.c_int, wintypes.WPARAM, wintypes.LPARAM)

user32.SetWindowsHookExW.argtypes = [ctypes.c_int, HOOKPROC, wintypes.HINSTANCE, wintypes.DWORD]
user32.SetWindowsHookExW.restype = wintypes.HHOOK
user32.CallNextHookEx.argtypes = [wintypes.HHOOK, ctypes.c_int, wintypes.WPARAM, wintypes.LPARAM]
user32.CallNextHookEx.restype = LRESULT
user32.UnhookWindowsHookEx.argtypes = [wintypes.HHOOK]
user32.UnhookWindowsHookEx.restype = wintypes.BOOL
user32.GetMessageW.argtypes = [ctypes.POINTER(wintypes.MSG), wintypes.HWND, wintypes.UINT, wintypes.UINT]
user32.GetMessageW.restype = wintypes.BOOL


class InputSafetyGuard:
    """
    Runs WH_KEYBOARD_LL + WH_MOUSE_LL on a dedicated Win32 message-pump thread:
    - Physical Esc + Esc within 400ms -> kill_event (<5ms latency)
    - Physical mouse move (>=12px deadzone) or click while agents active -> yield_event (<2ms)
    """

    def __init__(self, esc_window_s: float = 0.40, move_deadzone_px: float = 12.0):
        self.kill_event = threading.Event()
        self.yield_event = threading.Event()
        self.agents_active = False  # Toggle True only while Aether cursors are running

        self._esc_window_s = esc_window_s
        self._move_deadzone_px = move_deadzone_px
        self._last_esc_ts = 0.0
        self._last_phys_pt: tuple[int, int] | None = None
        self._thread_id: int = 0
        self._thread: threading.Thread | None = None

        # Keep strong references so ctypes callbacks are never garbage-collected
        self._kb_proc = HOOKPROC(self._on_keyboard)
        self._ms_proc = HOOKPROC(self._on_mouse)

    def _on_keyboard(self, nCode: int, wParam: int, lParam: int) -> int:
        if nCode >= 0 and wParam in (WM_KEYDOWN, WM_SYSKEYDOWN):
            info = ctypes.cast(lParam, ctypes.POINTER(KBDLLHOOKSTRUCT)).contents
            is_synthetic = bool(info.flags & LLKHF_INJECTED) or (info.dwExtraInfo == AETHER_EXTRA_INFO)
            is_key_down = (info.flags & LLKHF_UP) == 0
            if not is_synthetic and is_key_down and info.vkCode == VK_ESCAPE:
                now = time.perf_counter()
                if (now - self._last_esc_ts) <= self._esc_window_s:
                    self.kill_event.set()
                    self._last_esc_ts = 0.0
                else:
                    self._last_esc_ts = now
        return user32.CallNextHookEx(None, nCode, wParam, lParam)

    def _on_mouse(self, nCode: int, wParam: int, lParam: int) -> int:
        if nCode >= 0 and self.agents_active:
            info = ctypes.cast(lParam, ctypes.POINTER(MSLLHOOKSTRUCT)).contents
            is_synthetic = bool(info.flags & LLMHF_INJECTED) or (info.dwExtraInfo == AETHER_EXTRA_INFO)
            if not is_synthetic:
                if wParam in (WM_LBUTTONDOWN, WM_RBUTTONDOWN):
                    self.yield_event.set()
                elif wParam == WM_MOUSEMOVE:
                    pt = (info.pt.x, info.pt.y)
                    if self._last_phys_pt is None:
                        self._last_phys_pt = pt
                    elif math.hypot(pt[0] - self._last_phys_pt[0], pt[1] - self._last_phys_pt[1]) >= self._move_deadzone_px:
                        self._last_phys_pt = pt
                        self.yield_event.set()
        return user32.CallNextHookEx(None, nCode, wParam, lParam)

    def start(self) -> None:
        self._thread = threading.Thread(target=self._run_pump, name="AetherHookGuard", daemon=True)
        self._thread.start()

    def _run_pump(self) -> None:
        self._thread_id = ctypes.windll.kernel32.GetCurrentThreadId()
        kb_hook = user32.SetWindowsHookExW(WH_KEYBOARD_LL, self._kb_proc, None, 0)
        ms_hook = user32.SetWindowsHookExW(WH_MOUSE_LL, self._ms_proc, None, 0)
        msg = wintypes.MSG()
        try:
            while user32.GetMessageW(ctypes.byref(msg), None, 0, 0) > 0:
                user32.TranslateMessage(ctypes.byref(msg))
                user32.DispatchMessageW(ctypes.byref(msg))
        finally:
            if kb_hook:
                user32.UnhookWindowsHookEx(kb_hook)
            if ms_hook:
                user32.UnhookWindowsHookEx(ms_hook)

    def stop(self) -> None:
        if self._thread_id:
            user32.PostThreadMessageW(self._thread_id, WM_QUIT, 0, 0)
```

---

## 4. Premium Minimal UI Design System & Free Visual Assets

### 4.1 Free Open-Source SVG Icon Sets

| Icon Set | License | Count (2026) | Grid / Stroke | Best Role in Aether |
| :--- | :--- | :--- | :--- | :--- |
| **Lucide Icons** (`lucide-icons/lucide`) *(Primary)* | **ISC** (MIT for Feather base) | ~2,100+ outline SVGs | 24×24, `1.75–2px` stroke | Minimalist Spotlight bar, Dock action buttons, cursor status glyphs (`sparkles`, `pause`, `square`, `shield-alert`, `mouse-pointer-2`, `command`) |
| **Microsoft Fluent UI System Icons** (`microsoft/fluentui-system-icons`) | **MIT** | ~4,300+ SVGs (Regular + Filled) | 20×20 / 24×24 | Native Windows 11 settings, window/screen/accessibility controls |
| **Tabler Icons** (`tabler/tabler-icons`) | **MIT** | ~6,250+ SVGs (5,200 outline + 1,050 filled) | 24×24, `2px` stroke | Fallback for niche automation/workflow icons missing from Lucide |

#### HiDPI Tinted SVG Loader for PySide6 (`QtSvg`)

```python
from PySide6.QtCore import QByteArray, QSize, Qt
from PySide6.QtGui import QColor, QIcon, QPainter, QPixmap
from PySide6.QtSvg import QSvgRenderer

def load_tinted_svg_pixmap(svg_path: str, size_px: int, color: QColor, dpr: float = 1.0) -> QPixmap:
    """Render an SVG sharply at exact physical DPR and tint via SourceIn."""
    phys = max(1, int(round(size_px * dpr)))
    pm = QPixmap(phys, phys)
    pm.fill(Qt.GlobalColor.transparent)
    renderer = QSvgRenderer(svg_path)
    p = QPainter(pm)
    p.setRenderHint(QPainter.RenderHint.Antialiasing, True)
    renderer.render(p)
    p.setCompositionMode(QPainter.CompositionMode.CompositionMode_SourceIn)
    p.fillRect(pm.rect(), color)
    p.end()
    pm.setDevicePixelRatio(dpr)
    return pm
```

---

### 4.2 Typography System

- **Primary UI Font:** **`Segoe UI Variable`** (`Segoe UI Variable Text` / `Segoe UI Variable Display` / `Segoe UI Variable Small`) — pre-installed on every Windows 11 PC with optical sizing (`opsz`) and crisp ClearType subpixel rendering. Zero download, zero licensing friction.
- **Optional Bundled Editorial Fallback:** **`Inter` v4.x** (SIL OFL 1.1; tall x-height, tabular figures `tnum` for live step/latency readouts).
- **Monospace Font:** **`Cascadia Mono`** (pre-installed on Win11, SIL OFL) or **`JetBrains Mono`** (SIL OFL) for keycap badges (`Alt+Space`, `Esc×2`) and coordinate logs.

| Token | Font Family | Size | Weight | Letter Spacing | Use |
| :--- | :--- | :--- | :--- | :--- | :--- |
| `type.spotlight` | Segoe UI Variable Display | `16px` | 400 (Regular) | `-0.01em` | Spotlight command input |
| `type.title` | Segoe UI Variable Text | `13px` | 600 (SemiBold) | `-0.005em` | Dock drawer headers, confirmation titles |
| `type.body` | Segoe UI Variable Text | `12.5px` | 400 (Regular) | `0` | Live step descriptions & status |
| `type.pill` | Segoe UI Variable Small | `11px` | 600 (SemiBold) | `+0.01em` | Floating cursor name/action pills |
| `type.mono` | Cascadia Mono | `11px` | 500 (Medium) | `0` | Keycaps, latency (`4ms`), bounding coords |

---

### 4.3 Liquid-Glass Color Tokens & Per-Cursor Accent Palette

#### Obsidian Frosted Glass Surface Tokens

| Token | Value (Hex / RGBA) | Purpose |
| :--- | :--- | :--- |
| `glass.base` | `rgba(14, 15, 20, 0.58)` (`#0E0F14`) | Primary tint wash over live Win11 Desktop Acrylic |
| `glass.elevated` | `rgba(22, 24, 32, 0.72)` (`#161820`) | Expanded Dock drawer, hover cards, approval popover |
| `glass.input` | `rgba(255, 255, 255, 0.05)` | Spotlight input well & subtle hover pill fill |
| `glass.rim.top` | `rgba(255, 255, 255, 0.23)` | Top-left specular glass edge highlight (1px) |
| `glass.rim.bottom` | `rgba(255, 255, 255, 0.08)` | Bottom-right subdued glass rim (1px) |
| `glass.caustic` | `rgba(255, 255, 255, 0.09)` → `0.00` | Top 30% vertical sheen gradient |
| `text.primary` | `#F4F6FA` (96% white) | Primary input & titles (contrast > 13:1 on obsidian glass) |
| `text.secondary` | `#9CA3B4` | Secondary subtitles, inactive dock labels |
| `text.muted` | `#646C7E` | Keycap hints, idle timestamps |
| `state.danger` | `#F87171` (fill `rgba(248, 113, 113, 0.16)`) | `Esc+Esc` kill pulse, destructive action confirmation |
| `state.yield` | `#FBBF24` (fill `rgba(251, 191, 36, 0.14)`) | Human mouse takeover / paused indicator |

#### Multi-Cursor Accent Palette (High-Contrast Luminous Hues on Dark Glass)

| Cursor Slot | Role Example | Primary Accent | Soft Halo (`22%`) | Pill Text |
| :--- | :--- | :--- | :--- | :--- |
| **Cursor 1** | Orchestrator / Primary | `#38BDF8` *(Ice Cyan)* | `rgba(56, 189, 248, 0.22)` | `#06131C` |
| **Cursor 2** | Browser / Research | `#A78BFA` *(Electric Violet)* | `rgba(167, 139, 250, 0.22)` | `#0E081F` |
| **Cursor 3** | Code / Terminal | `#34D399` *(Mint Emerald)* | `rgba(52, 211, 153, 0.22)` | `#041A12` |
| **Cursor 4** | Media / Creative | `#FBBF24` *(Warm Amber)* | `rgba(251, 191, 36, 0.22)` | `#1C1302` |
| **Cursor 5** | Sheets / Data | `#FB7185` *(Rose Coral)* | `rgba(251, 113, 133, 0.22)` | `#1E060B` |
| **Cursor 6** | Verifier / Guard | `#818CF8` *(Soft Indigo)* | `rgba(129, 140, 248, 0.22)` | `#0A0C24` |

---

### 4.4 Geometry & Micro-Interaction Specifications

1. **Right-Side Floating Resting Dock (`LiquidGlassPanel`, `WS_EX_NOACTIVATE`):**
   - **Position:** Pinned `14px` inward from the primary monitor's right work-area edge, vertically centered.
   - **Collapsed Capsule:** `48px` wide × dynamic height (`64px` + `38px × active_cursor_count`, max `300px`), `border-radius: 24px` (full capsule). Shows luminous breathing cursor orbs in their resting slots + subtle top Aether glyph.
   - **Hover / Expanded Drawer:** Smoothly widens leftward to `236px` (`220ms`, cubic-bezier `(0.22, 1, 0.36, 1)`) showing each cursor's current micro-task, a 1-click Pause/Resume button, and an inline `Esc×2` stop badge.
   - **Idle Breathing:** Resting cursor orbs pulse gently (`opacity: 0.72 → 1.0`, 2.6s sine wave) only when active; static `0.85` when idle to preserve 0% CPU.
2. **Spotlight Command Bar (`LiquidGlassPanel`, `Alt+Space` global hotkey):**
   - **Position:** Horizontally centered on the cursor's active monitor, `22%` from top edge.
   - **Dimensions:** `620px × 56px` collapsed (`border-radius: 16px`), expands downward smoothly up to `360px` to stream live plan bullets or ask for destructive-action approval.
   - **Entrance / Dismiss:** `160ms` opacity `0 → 1` + vertical glide `-8px → 0` (`OutCubic`); dismisses cleanly on `Esc` or focus loss (`WA_WindowDeactivate`).
3. **Floating Cursor Visuals (Rendered on Per-Monitor Click-Through Overlay):**
   - **Pointer Vector:** Crisp custom 20×20 anti-aliased SVG/QPainter arrow with a `1.5px` white outer contour (ensures visibility over both dark and white target apps!) and cursor accent fill.
   - **Attached Action Pill:** Positioned `(+14px, +18px)` from hotspot, height `22px`, `border-radius: 11px`, dark obsidian fill `rgba(14, 15, 20, 0.86)` with `1px` accent rim, showing concise 2–3 word verb (`"Clicking Send"`, `"Reading tab"`).
   - **Click Ripple:** Expanding ring centered at hotspot (`radius 4px → 26px`, `stroke 2px → 0.5px`, `alpha 0.65 → 0`, `280ms` `OutCubic`).
   - **`Esc+Esc` Kill Feedback:** `180ms` crimson rim pulse on the right-side dock + all active cursors immediately abort flight and glide home to their dock slots.
