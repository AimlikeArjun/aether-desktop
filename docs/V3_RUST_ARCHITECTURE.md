# Aether v3.0 — Pure Native Rust Architecture & Wave 2 Interface Contract

**Target Binary**: `Aether.exe` (`~5–8 MB` standalone native Rust Win32 executable, zero Python runtime, zero external LLM API keys)  
**Brain & Multi-Turn Memory**: Antigravity IDE driving `Aether.exe --mcp` via `skill/aether-desktop/SKILL.md` + `SessionMemory`  
**Visual & Choreographic Standard**: 120fps Obsidian Liquid Glass + Higgsfield Multi-Cursor Engine (`1..=6` concurrent cursors, `0%` idle CPU)

---

## 1. Module Ownership Matrix (Zero File Collisions)

Every Wave 2 worker owns disjoint source paths and imports shared contracts exclusively from `crate::{protocol, physics, memory}`:

| Wave / Agent | Owned Files | Responsibility |
| :--- | :--- | :--- |
| **Wave 1 (`v3-core-types`)** *(LANDED)* | `src/protocol.rs`<br>`src/physics.rs`<br>`src/memory.rs` | Shared `serde` wire types, `0..=999` grid math, 120fps `PhysicsEngine`, thread-safe `SessionMemory`. **Do not break public signatures.** |
| **Wave 2 (`v3-win-input`)** | `src/win_input.rs` *(or `src/win_input/mod.rs` + submodules)* | Per-Monitor-V2 DPI, DXGI/GDI screen capture -> JPEG base64, `EnumWindows`, COM `IUIAutomation` (`0..=999`), single-window `WindowController` (`focus_or_open`), mutex-serialized `PhysicalInputArbiter` (`SendInput`), and `<1ms` `WH_KEYBOARD_LL` `Esc × 2` `KillSwitch`. |
| **Wave 2 (`v3-win-glass`)** | `src/win_glass.rs` *(or `src/win_glass/mod.rs` + submodules)* | Pure `tiny-skia` 120fps Liquid Glass vector cursor/trail/shockwave/dock renderer + Win32 `UpdateLayeredWindow` click-through overlay (`SW_HIDE` immediately when `!physics.has_active_motion()`), right-side DWM Acrylic dock HWND, and `Shell_NotifyIconW` system tray. |
| **Wave 2 (`v3-fl-studio`)** | `src/fl_studio.rs` *(or `src/fl_studio/mod.rs` + submodules)* | Pure-Rust 0-token scale-locked MIDI (`.mid` SMF) + Piano Roll JSON (`%TEMP%\aether_pianoroll_score.json`) beat engine (`trap`, `drill`, `boombap`, `lofi`, `house`, `synthwave`), atomic `AetherBridge` JSON RPC dropbox + heartbeat reader, WinMM `midiOutShortMsg` CC fast-path, and embedded FL script auto-installer. |
| **Wave 2 (`v3-mcp-bridge`)** | `src/main.rs`<br>`src/daemon.rs`<br>`src/mcp.rs`<br>`src/swarm.rs` | Dual-mode `Aether.exe` entrypoint (GUI daemon + localhost TCP IPC server on `127.0.0.1:49731` vs `--mcp` stdio JSON-RPC 2.0 server vs `--install-skill`), shared `AppState`, and concurrent `1..=6` `CursorLane` swarm executor. |

> **Cross-Platform Gate (`#[cfg(windows)]` + `#[cfg(not(windows))]`)**:  
> Every module **MUST** compile and pass `cargo test` on Linux (`x86_64-unknown-linux-gnu`) **and** cross-compile cleanly on Windows (`x86_64-pc-windows-msvc`). Wrap Win32 `windows::Win32::*` FFI blocks in `#[cfg(windows)]` and provide clean deterministic `#[cfg(not(windows))]` fallbacks so `cargo test` exercises all rendering, beat generation, swarm choreography, IPC, and MCP logic anywhere.

---

## 2. Wave 1 Foundation APIs (Already Implemented)

### 2.1 `crate::protocol`
- **Constants**:
  - `AETHER_VERSION: &str = "3.0.0"`
  - `MAX_CURSORS: usize = 6`
  - `NORM_GRID_MAX: f32 = 999.0`
  - `DEFAULT_IPC_ADDR: &str = "127.0.0.1:49731"`
  - `CURSOR_PALETTE: [&str; 8]`
- **Helpers**:
  - `norm_to_px(norm_x: f32, norm_y: f32, screen_w: u32, screen_h: u32) -> (f32, f32)`
  - `px_to_norm(px_x: f32, px_y: f32, screen_w: u32, screen_h: u32) -> (u16, u16)`
  - `slot_color_hex(slot: usize) -> &'static str`
  - `parse_hex_rgba(hex: &str, default_alpha: u8) -> [u8; 4]`
  - `format_uia_compact_table(elements: &[UiElement]) -> String`
- **Core Types**:
  - `CursorRole` (`Navigator`, `Worker`, `Specialist`, `Auditor`)
  - `CursorState` (`Docked`, `Launching`, `Moving`, `Acting`, `Waiting`, `Auditing`, `Returning`, `Paused`, `Error`)
  - `PaceMode` (`Smooth`, `Fast` [default], `Insane`) with `.launch_duration_s()`, `.spring_omega()`, `.return_duration_s()`, `.move_settle_ms()`, `.click_hold_ms()`, `.inter_action_delay_ms()`
  - `TrailPoint`, `CursorVisual`, `RippleVisual`, `AnnotationKind`, `AnnotationMark`
  - `SwarmAction` (`#[serde(tag = "action", rename_all = "snake_case")]`: `Move`, `Click`, `DoubleClick`, `RightClick`, `Drag`, `TypeText`, `Hotkey`, `KeyPress`, `Scroll`, `Wait`, `FocusOrOpen`, `FlMidi`, `FlBeat`)
  - `CursorLane`, `SwarmRunRequest` (`.resolved_lanes()`), `LaneRunResult`, `SwarmRunResult`
  - `FocusOrOpenRequest`, `FocusOrOpenResult`
  - `FlBeatRequest`, `FlNote`, `FlPianoRollPayload`, `FlBeatResult`, `FlStatus`
  - `ScreenRect`, `WindowInfo`, `UiElement`, `ObserveRequest`, `ObserveResult`
  - `TrackedApp`, `TrackedUrl`, `ActionHistoryEntry`, `FlPatternRecord`, `FlSessionContext`, `SessionMemorySnapshot`
  - `DaemonStatus`, `IpcCommand`, `IpcResponse`, `IpcRequestEnvelope`, `IpcResponseEnvelope`

### 2.2 `crate::physics`
- `pub type SharedPhysics = Arc<Mutex<PhysicsEngine>>;`
- `PhysicsEngine::shared(screen_width: u32, screen_height: u32, pace: PaceMode) -> SharedPhysics`
- Key methods on `PhysicsEngine`:
  - `set_pace(&mut self, pace: PaceMode)` / `pace(&self) -> PaceMode`
  - `set_screen_size(&mut self, width: u32, height: u32)` / `screen_size(&self) -> (u32, u32)`
  - `set_dock_slot_position(&mut self, slot: usize, dock_x: f32, dock_y: f32)`
  - `launch_cursor(&mut self, slot: usize, target_x: f32, target_y: f32, role: CursorRole, name: Option<&str>, color_hex: Option<&str>, label: Option<&str>)`
  - `move_cursor_to(&mut self, slot: usize, target_x: f32, target_y: f32, label: Option<&str>)`
  - `set_cursor_state(&mut self, slot: usize, state: CursorState, label: Option<&str>)`
  - `trigger_click(&mut self, slot: usize, at: Option<(f32, f32)>, label: Option<&str>)`
  - `return_cursor_to_dock(&mut self, slot: usize)` (`0.12s` return arc -> `240ms` dock landing shimmer)
  - `recall_all_to_dock(&mut self)` / `emergency_hide_all(&mut self)`
  - `add_annotation(&mut self, mark: AnnotationMark)` / `clear_annotations(&mut self)`
  - `has_active_motion(&self) -> bool` (**overlay `SW_HIDE` gate!**)
  - `has_dock_shimmer(&self) -> bool` (**dock `240ms` landing shimmer gate!**)
  - `is_completely_idle(&self) -> bool`
  - `tick(&mut self, dt_s: f32) -> OverlayFrame` / `snapshot_frame(&self) -> OverlayFrame` / `snapshot_cursors(&self) -> Vec<CursorVisual>`

### 2.3 `crate::memory`
- `SessionMemory::new() -> Self` (`Clone + Send + Sync`, wraps `Arc<RwLock<...>>`)
- `normalize_app_key(raw: &str) -> String`, `is_browser_app_key(app_key: &str) -> bool`
- `reconcile_open_windows(&self, live_windows: &[WindowInfo])`
- `find_matching_window(&self, app_query: &str, title_hint: Option<&str>, live_windows: &[WindowInfo]) -> Option<WindowInfo>`
- `record_focus_or_open(&self, req: &FocusOrOpenRequest, res: &FocusOrOpenResult)`
- `record_url(&self, url: &str, browser: &str)`
- `record_action(&self, summary: impl Into<String>, ok: bool)`
- `record_swarm_run(&self, req: &SwarmRunRequest, res: &SwarmRunResult)`
- `record_fl_beat(&self, res: &FlBeatResult)`
- `sync_fl_status(&self, status: &FlStatus)`
- `remember(&self, key: impl Into<String>, value: impl Into<String>) -> SessionMemorySnapshot`
- `forget(&self, key: &str) -> SessionMemorySnapshot`
- `snapshot(&self) -> SessionMemorySnapshot`

---

## 3. Exact Wave 2 Module Interfaces

### 3.1 `src/win_input.rs` (`v3-win-input`)

```rust
use std::sync::Arc;
use crate::memory::SessionMemory;
use crate::protocol::{
    FlStatus, FocusOrOpenRequest, FocusOrOpenResult, ObserveRequest, ObserveResult, WindowInfo,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseButton {
    Left,
    Right,
    Middle,
}

/// Hardware-level `<1ms` double-Escape (`Esc × 2` within 450ms) kill switch.
/// On Windows: spawns a dedicated `WH_KEYBOARD_LL` message-pump thread that
/// NEVER blocks or eats keystrokes (unconditionally calls `CallNextHookEx`).
pub struct KillSwitch { /* AtomicBool tripped + AtomicU64 count + hook thread handle */ }

impl KillSwitch {
    pub fn new() -> Arc<Self>;
    pub fn start_global_hook(self: &Arc<Self>);
    pub fn trip(&self);
    pub fn reset_for_run(&self);
    pub fn is_tripped(&self) -> bool;
    pub fn trigger_count(&self) -> u64;
    pub fn register_on_trip(&self, cb: Box<dyn Fn() + Send + Sync + 'static>);
    pub fn shutdown(&self);
}

/// Mutex-serialized physical Win32 `SendInput` arbiter.
/// Visual cursors glide concurrently in `PhysicsEngine` at 120fps, while each
/// physical click/drag/keystroke briefly locks `PhysicalInputArbiter` so
/// concurrent `CursorLane`s never stomp each other's OS cursor coordinates.
#[derive(Clone)]
pub struct PhysicalInputArbiter { /* Arc<tokio::sync::Mutex<...>> + Arc<KillSwitch> */ }

impl PhysicalInputArbiter {
    pub fn new(kill_switch: Arc<KillSwitch>) -> Self;
    /// Initialize Per-Monitor-V2 DPI awareness once at daemon startup.
    pub fn init_dpi_awareness();
    /// Returns `(primary_width_px, primary_height_px, dpi_scale)`.
    pub fn screen_metrics(&self) -> (u32, u32, f32);
    pub async fn move_mouse_px(&self, x: f32, y: f32) -> Result<(), String>;
    pub async fn click_px(&self, x: f32, y: f32, button: MouseButton, hold_ms: u64) -> Result<(), String>;
    pub async fn double_click_px(&self, x: f32, y: f32, hold_ms: u64) -> Result<(), String>;
    pub async fn drag_px(&self, from_x: f32, from_y: f32, to_x: f32, to_y: f32, duration_ms: u64) -> Result<(), String>;
    pub async fn type_text_unicode(&self, text: &str, clear_first: bool, press_enter: bool) -> Result<(), String>;
    pub async fn hotkey(&self, keys: &[String]) -> Result<(), String>;
    pub async fn key_press(&self, key: &str, repeat: u32) -> Result<(), String>;
    pub async fn scroll_px(&self, x: Option<(f32, f32)>, delta_y: i32, delta_x: i32) -> Result<(), String>;
    pub fn release_all_modifiers_sync(&self);
}

/// Zero-token UIA + top-level window enumerator + fast JPEG screen capture.
#[derive(Clone, Default)]
pub struct DesktopObserver { /* stateless or pooled capture handle */ }

impl DesktopObserver {
    pub fn new() -> Self;
    pub fn enumerate_windows(&self) -> Vec<WindowInfo>;
    pub fn observe(
        &self,
        req: &ObserveRequest,
        memory: &SessionMemory,
        fl_status: Option<FlStatus>,
    ) -> Result<ObserveResult, String>;
}

/// Single-instance window reuse controller (`aether_focus_or_open`).
pub struct WindowController;

impl WindowController {
    /// 1. Enumerates live windows and queries `memory.find_matching_window(&req.app, req.title_hint.as_deref(), &windows)`.
    /// 2. If found: `ShowWindow(SW_RESTORE)` if minimized + `SetForegroundWindow` (using `AttachThreadInput` fallback).
    ///    If `req.url` is `Some` and app is a browser (`is_browser_app_key`), opens/navigates cleanly (`Ctrl+T` or `Ctrl+L` -> URL -> `Enter`).
    /// 3. Only if NOT running and `req.launch_if_missing`: spawns via `ShellExecuteW` / `Command`, waits up to 2.5s for HWND, and records into `memory`.
    pub async fn focus_or_open(
        req: &FocusOrOpenRequest,
        memory: &SessionMemory,
        observer: &DesktopObserver,
        arbiter: &PhysicalInputArbiter,
    ) -> Result<FocusOrOpenResult, String>;
}
```

---

### 3.2 `src/win_glass.rs` (`v3-win-glass`)

```rust
use std::sync::Arc;
use crate::physics::{OverlayFrame, SharedPhysics};
use crate::win_input::KillSwitch;

/// Cross-platform pure `tiny-skia` Liquid Glass renderer (100% testable on Linux & Windows).
pub struct GlassRenderer {
    // Reusable tiny_skia::Pixmap buffers for overlay & right-side dock
}

impl GlassRenderer {
    pub fn new(overlay_w: u32, overlay_h: u32) -> Self;
    pub fn resize_overlay(&mut self, w: u32, h: u32);
    /// Render active cursors, 14-pt tapered glowing trails, `180ms` dual-ring click shockwaves,
    /// and `AnnotationMark`s onto a premultiplied RGBA `tiny_skia::Pixmap`.
    pub fn render_overlay_rgba(&mut self, frame: &OverlayFrame) -> &[u8];
    /// Render the monochrome Obsidian (`#0E1016` @ ~82% alpha, `1px` specular white border)
    /// right-side capsule dock with 6 cursor slots, idle breathing, and `240ms` landing shimmers.
    pub fn render_dock_rgba(&mut self, frame: &OverlayFrame) -> (u32, u32, &[u8]);
    /// Swizzle premultiplied RGBA -> premultiplied BGRA in-place for Win32 `UpdateLayeredWindow`.
    pub fn rgba_to_bgra_in_place(buf: &mut [u8]);
}

/// Handle controlling the dedicated Win32 120fps GUI + Tray thread.
#[derive(Clone)]
pub struct GlassEngineHandle { /* command channel + atomic visibility flags */ }

impl GlassEngineHandle {
    /// Spawns the Win32 UI thread:
    /// - Fullscreen click-through overlay HWND:
    ///   `WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE`
    ///   + `SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE)` (best-effort)
    /// - Right-side Acrylic dock HWND (`DWMWA_SYSTEMBACKDROP_TYPE = 3`, rounded corners)
    ///   reporting exact slot screen positions into `physics.set_dock_slot_position(slot, x, y)`.
    /// - System tray icon (`Shell_NotifyIconW`) with `Toggle Dock`, `Emergency Stop`, `Quit`.
    /// - **0% Idle CPU Rule**: When `!frame.has_active_motion`, IMMEDIATELY calls
    ///   `ShowWindow(overlay_hwnd, SW_HIDE)`. When `physics.is_completely_idle()`, pauses
    ///   the 120Hz multimedia timer until `.wake()` is called!
    pub fn spawn(
        physics: SharedPhysics,
        kill_switch: Arc<KillSwitch>,
        on_quit: Arc<dyn Fn() + Send + Sync + 'static>,
    ) -> Self;

    /// Wake the 120Hz render loop immediately whenever new cursor motion/annotations start.
    pub fn wake(&self);
    pub fn set_dock_visible(&self, visible: bool);
    pub fn hide_overlay_now(&self);
    pub fn is_overlay_visible(&self) -> bool;
    pub fn is_dock_visible(&self) -> bool;
    pub fn shutdown(&self);
}
```

> **CRITICAL Win32 `UpdateLayeredWindow` Color Rule**:  
> `tiny-skia` produces premultiplied `[R, G, B, A]`, whereas Win32 32-bpp DIB sections passed to `UpdateLayeredWindow(..., ULW_ALPHA)` read `[B, G, R, A]`. Always swizzle `R <-> B` when copying into the DIB section so `#38BDF8` Ice Cyan renders as Ice Cyan rather than Orange!

---

### 3.3 `src/fl_studio.rs` (`v3-fl-studio`)

```rust
use crate::memory::SessionMemory;
use crate::protocol::{FlBeatRequest, FlBeatResult, FlPianoRollPayload, FlStatus};

/// Embedded Python scripts compiled directly into `Aether.exe` (zero loose external files needed!).
pub const EMBEDDED_AETHER_BRIDGE_PY: &str = include_str!("../fl_scripts/device_AetherBridge.py");
pub const EMBEDDED_AETHER_APPLY_PYSCRIPT: &str = include_str!("../fl_scripts/aether_apply.pyscript");

#[derive(Clone)]
pub struct FlStudioEngine { /* RPC dir path + optional WinMM MIDI port mutex */ }

impl FlStudioEngine {
    pub fn new() -> Self;
    /// Auto-installs `device_AetherBridge.py` and `aether_apply.pyscript` into
    /// `%USERPROFILE%\Documents\Image-Line\FL Studio\Settings\...` when FL Studio's folder exists.
    pub fn ensure_scripts_installed(&self) -> Result<(), String>;
    /// Reads `%TEMP%\aether_fl_heartbeat.json` (fresh if `<6s` old) + detected WinMM MIDI port.
    pub fn get_status(&self) -> FlStatus;
    pub fn is_bridge_connected(&self) -> bool;
    pub fn midi_port_name(&self) -> Option<String>;
    /// Sends an atomic JSON RPC request (`%TEMP%\aether_fl_rpc.json` -> `aether_fl_rpc_resp.json`)
    /// + optional WinMM `midiOutShortMsg` CC 119=127 doorbell (or direct MIDI CC when `cc` is `Some`).
    pub async fn send_command(
        &self,
        command: &str,
        params: serde_json::Value,
        cc: Option<u8>,
        value: Option<u8>,
        channel: Option<u8>,
    ) -> Result<serde_json::Value, String>;
    /// Pure-Rust 0-token music-theory beat generator (`trap`, `drill`, `boombap`, `lofi`, `house`, `synthwave`
    /// across `minor`, `major`, `harmonic_minor`, `phrygian`, `dorian`):
    /// 1. Generates scale-locked `FlPianoRollPayload` (`ppq = 96`).
    /// 2. Atomically writes `%TEMP%\aether_pianoroll_score.json` for `aether_apply.pyscript`.
    /// 3. Writes Standard MIDI File (`.mid` SMF) to `%TEMP%\aether_<genre>_<stem>.mid`.
    /// 4. If `req.apply_rpc`: dispatches `set_tempo` + `select_pattern` via `send_command`.
    /// 5. Records musical context into `memory.record_fl_beat(&res)`.
    pub async fn generate_beat(
        &self,
        req: &FlBeatRequest,
        memory: &SessionMemory,
    ) -> Result<FlBeatResult, String>;
}
```

---

### 3.4 `src/main.rs`, `src/daemon.rs`, `src/mcp.rs`, `src/swarm.rs` (`v3-mcp-bridge`)

#### Shared `AppState` (`src/daemon.rs`)
```rust
pub struct AppState {
    pub started_at: std::time::Instant,
    pub ipc_addr: String,
    pub physics: SharedPhysics,
    pub memory: SessionMemory,
    pub kill_switch: Arc<KillSwitch>,
    pub arbiter: PhysicalInputArbiter,
    pub observer: DesktopObserver,
    pub glass: GlassEngineHandle,
    pub fl: FlStudioEngine,
}
```

#### Concurrent Multi-Cursor Swarm Executor (`src/swarm.rs`)
1. Resets `state.kill_switch.reset_for_run()`, updates `physics.set_pace(req.pace)`, stages any `req.annotations`, and calls `state.glass.wake()`.
2. Resolves `1..=6` lanes via `req.resolved_lanes()` and spawns one concurrent `tokio::spawn` task per `CursorLane`:
   - Before each action, checks `state.kill_switch.is_tripped()`. If tripped, aborts immediately (`killed_by_user = true`), calls `arbiter.release_all_modifiers_sync()`, and recalls all cursors!
   - Converts `0..=999` coordinates (`!raw_px`) to physical pixels via `protocol::norm_to_px(x, y, screen_w, screen_h)`.
   - Updates `PhysicsEngine` target (`launch_cursor` / `move_cursor_to`) and calls `glass.wake()`, awaits flight arrival (`pace.launch_duration_s()` on first dock launch, `pace.move_settle_ms()` on spring glides) so the user sees silky Higgsfield cursor choreography, then acquires `PhysicalInputArbiter` to fire `SendInput` and calls `physics.trigger_click(...)` for the `180ms` dual-ring shockwave!
3. When all lanes complete (and `req.return_to_dock == true`), calls `physics.recall_all_to_dock()` + `glass.wake()` so every cursor snaps back along its `0.12s` return arc into its dock slot with a `240ms` landing shimmer, after which the overlay immediately hides (`SW_HIDE`)!
4. Logs the wave via `state.memory.record_swarm_run(&req, &result)`.

#### Dual-Mode CLI & Antigravity MCP Server (`src/main.rs` + `src/mcp.rs`)
- **`Aether.exe` (no args or `--daemon`)**:
  - Single-instance check: tries `Ping` on `127.0.0.1:49731` (`AETHER_IPC_ADDR` env override). If already alive, wakes dock and exits `0`.
  - Initializes Per-Monitor-V2 DPI, installs FL scripts best-effort, starts `KillSwitch` hook, spawns `GlassEngineHandle` (Right-Side Acrylic Dock + click-through Overlay + System Tray), and runs the newline-delimited JSON `IpcRequestEnvelope` -> `IpcResponseEnvelope` TCP server on `127.0.0.1:49731`.
- **`Aether.exe --mcp`**:
  - Connects to `127.0.0.1:49731`; if not running, auto-spawns `Aether.exe --daemon` detached and waits up to `3s` for `IpcCommand::Ping` -> `IpcResponse::Pong`.
  - Speaks MCP JSON-RPC 2.0 over `stdin`/`stdout` (`initialize`, `notifications/initialized`, `ping`, `tools/list`, `tools/call`) exposing all 7 tools defined in `skill/aether-desktop/SKILL.md`:
    1. `aether_observe` (returns both MCP `text` JSON summary + MCP `image` content block `mimeType: "image/jpeg"` when `screenshot_jpeg_base64` is present!)
    2. `aether_swarm_run`
    3. `aether_focus_or_open`
    4. `aether_fl_beat`
    5. `aether_remember`
    6. `aether_status`
    7. `aether_emergency_stop`
- **`Aether.exe --install-skill`**:
  - Writes `include_str!("../skill/aether-desktop/SKILL.md")` into the user's Antigravity skills folder and prints ready-to-paste `mcp_config.json` configuration pointing to `Aether.exe --mcp`.
- **Windows Subsystem Note**:
  - Use `#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]` in `src/main.rs`: double-clicking `Aether.exe` opens zero console window, while parent-spawned `Aether.exe --mcp` still inherits valid redirected `stdin`/`stdout` pipes from Antigravity IDE!
