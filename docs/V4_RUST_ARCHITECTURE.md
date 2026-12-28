# Aether v4.0 — Pure Native Rust Architecture & Wave 3 Disjoint Builder Contract

**Target Binary**: `Aether.exe` (`< 4.5 MB` standalone native Rust Windows 11 executable, zero Python runtime, zero paid API keys)  
**Brain & Multi-Turn Memory**: Zero-token local Instant Command Router (`<10ms`) + Antigravity IDE MCP (`Stdio` & Streamable HTTP on `127.0.0.1:47821`) + `SessionMemory`  
**Operating Modes**: **`Skydive`** (**DEFAULT** — 1 ultra-fast cursor, `75ms` upward-arc launch, overlapping actuation) · **`Burst`** (`2..=8` staggered `65ms` parallel cursors) · **`Team`** (`2..=6` coordinated `110ms` specialist cursors across independent windows)  
**New v4.0 UX Surfaces**: Movable Liquid Glass Prompt Bar · Quick Tasks Drawer (`YouTube`, `Chrome`, `GitHub` + custom tasks) · Zero-Cost Windows 11 Live Voice (`Ctrl+Space` PTT)

---

## 1. Strict Wave 3 Module Ownership Matrix (Zero File Collisions)

Every Wave 3 builder owns **strictly disjoint files** and builds against the locked Wave 2 contracts in `crate::{protocol, config, instant, physics, memory}`:

| Wave / Agent | Owned Files (EXCLUSIVE) | Responsibility |
| :--- | :--- | :--- |
| **Wave 2 (`v4-arch`)** *(LOCKED)* | `Cargo.toml`<br>`src/protocol.rs`<br>`src/config.rs`<br>`src/instant.rs`<br>`src/physics.rs` | v4.0 wire types (`OperatingMode`, `QuickTask`, `PromptSubmitRequest/Result`, `VoiceState`, new `IpcCommand`/`IpcResponse`), atomic `ConfigStore`, `<10ms` 0-token `instant::try_route_instant`, `75ms` `Skydive` / `65ms` `Burst` / `110ms` `Team` `PhysicsEngine` + `listening_rms` & `thinking_shimmer`, and pre-enabled `windows 0.58` WIC/WGC/Speech features. **Do not break public signatures.** |
| **Wave 3A (`v4-win-speed`)** | `src/platform/capture.rs`<br>`src/platform/uia.rs`<br>`src/platform/input.rs`<br>`src/platform/hooks.rs` | Persistent 3-buffer `Windows.Graphics.Capture` stream + native Win32 WIC `IWICImagingFactory` JPEG (`<12ms`) + pre-JPEG password-manager blackout + 3-stage `ChangeGate` & `smart_settle`; single-roundtrip `ElementFromHandleBuildCache` UIA (`2s` COM timeouts, `IsPassword` fail-closed) + zero-mouse-steal `UIA Invoke/SetValue/Toggle` & `PostMessageW`; `GetAsyncKeyState` modifier guard, Win11 Notepad `15ms` safe typing, destructive-hotkey gate, and `Ctrl+Space` PTT hook + hook-loss fail-safe. *(Do NOT edit `src/platform/mod.rs` — export functions directly from `capture`, `uia`, `input`, `hooks`.)* |
| **Wave 3B (`v4-liquid-ui`)** | `src/platform/mod.rs`<br>`src/platform/dock.rs`<br>`src/platform/overlay.rs`<br>`src/platform/text.rs`<br>`src/platform/prompt_bar.rs` *(NEW)* | Movable bottom-center Obsidian Liquid Glass Prompt Bar (drag-persisted via `ConfigStore::set_prompt_bar_pos`, inline `Skydive \| Burst \| Team` pill, text entry, Mic orb, inline `Stop` pill) + Quick Tasks Drawer (`YouTube`, `Chrome`, `GitHub` + custom tasks matching `image_4.png`); overlay rendering for live `listening_rms` voice rings & `1.1s` diagonal `thinking_shimmer`; dock v4.0 cleanup removing obsolete `"Test Burst (1.5s)"`, main-card `"Quit Aether"`, and `"Antigravity MCP + SKILL ready ✓"` copy. |
| **Wave 3C (`v4-voice-prompt`)** | `src/voice/mod.rs` *(NEW)*<br>`src/voice/mic.rs` *(NEW)*<br>`src/voice/vad.rs` *(NEW)*<br>`src/voice/early.rs` *(NEW)*<br>`src/voice/stt.rs` *(NEW)* | 100% zero-cost, zero-API-key Windows 11 Live Voice engine: `16 kHz` `16-bit PCM mono` `30ms` WASAPI/`waveInOpen` mic capture + `AudioLevel` RMS -> `PhysicsEngine::set_listening_rms`; pure-Rust `EnergyVAD` with `750ms` Noise Escape; speculative `EarlyTranscriber` (`250ms` pre-release pause); **Tier 1** WinRT `Windows.Media.SpeechRecognition.SpeechRecognizer` (0 MB download, live partial captions) + SAPI fallback + **Tier 2** auto-detected loopback `whisper.cpp` (`127.0.0.1:8178`). *(Do NOT edit `src/main.rs` — `v4-bridge` declares `pub mod voice;`.)* |
| **Wave 3D (`v4-bridge`)** | `src/main.rs`<br>`src/ipc.rs`<br>`src/mcp.rs`<br>`src/installer.rs` | Wire `pub mod voice;`, `ConfigStore`, `VoiceEngine`, and Prompt Bar / Drawer callbacks into `AppState`; execute `IpcCommand::{SetMode, SubmitPrompt, TogglePromptBar, ToggleDrawer, AddCustomTask, RemoveCustomTask, ListQuickTasks, ToggleVoice}` end-to-end (`SubmitPrompt` -> `instant::try_route_instant` `<10ms` local dispatch, else `thinking_shimmer = true` + MCP prompt queue); upgrade `SwarmExecutor` for `Skydive` (`44ms` overlapping actuation, 1 cursor), `Burst` (`2..=8` parallel UIA/input lanes), and `Team` (`2..=6` independent window-bound specialist cursors). |

> **Cross-Platform Gate (`#[cfg(windows)]` + `#[cfg(not(windows))]`)**:  
> Every module **MUST** compile and pass `cargo test` with **0 warnings** on Linux (`x86_64-unknown-linux-gnu`) **and** cross-compile cleanly on Windows (`x86_64-pc-windows-msvc`). Gate all `windows::*` calls behind `#[cfg(windows)]` and provide deterministic `#[cfg(not(windows))]` fallbacks and unit tests.

---

## 2. Locked Wave 2 Foundation Contracts (Already Implemented & Tested)

### 2.1 `Cargo.toml` Pre-Enabled `windows = "0.58"` Features
All Win32 & WinRT features required by Wave 3 are already enabled in `Cargo.toml`:
- **WIC Hardware JPEG**: `Win32_Graphics_Imaging`, `Win32_System_Com_StructuredStorage`
- **Persistent WGC Capture**: `Foundation`, `Foundation_Collections`, `Graphics_Capture`, `Graphics_DirectX`, `Graphics_DirectX_Direct3D11`, `Storage_Streams`, `Win32_System_WinRT`, `Win32_System_WinRT_Direct3D11`, `Win32_System_WinRT_Graphics_Capture`
- **Zero-Cost Windows Speech & Audio**: `Globalization`, `Media_SpeechRecognition`, `Win32_Media_Speech`, `Win32_Media_Audio`, `Win32_Media`
- **DWM Acrylic, Layered Glass, UIA & Hooks**: `Win32_Graphics_Dwm`, `Win32_Graphics_Gdi`, `Win32_UI_Accessibility`, `Win32_UI_HiDpi`, `Win32_UI_Input_KeyboardAndMouse`, `Win32_UI_WindowsAndMessaging`, `Win32_UI_Shell`

### 2.2 `crate::protocol`
- **Version & Limits**:
  - `pub const AETHER_VERSION: &str = "4.0.0";`
  - `pub const MAX_CURSORS: usize = 6;` (visual right-side dock slots `0..6`)
  - `pub const MAX_BURST_LANES: usize = 8;` (parallel rapid-fire `Burst` lanes `0..8`)
- **`OperatingMode`** (`#[serde(rename_all = "snake_case")]`, `Default = OperatingMode::Skydive`):
  - `OperatingMode::Skydive` (**DEFAULT**): `1` cursor max, `0.075s` (`75ms`) upward-arc launch, `omega = 74.0`, `0.095s` (`95ms`) dock return, `overlaps_actuation() == true`.
  - `OperatingMode::Burst`: `2..=8` cursors, `0.065s` (`65ms`) launch + `0.010s` (`10ms`) per-slot stagger, `omega = 72.0`, `0.105s` dock return, `overlaps_actuation() == true`.
  - `OperatingMode::Team`: `2..=6` specialist cursors, `0.110s` (`110ms`) role-differentiated flights, `omega = 62.0`, `0.120s` dock return.
  - Helpers: `.display_name()`, `.next()`, `.min_cursors()`, `.max_cursors()`, `.launch_duration_s()`, `.spring_omega()`, `.return_duration_s()`, `.slot_stagger_s()`, `.overlaps_actuation()`.
  - Embedded on `DaemonStatus.mode` and `SwarmRunRequest.mode` (`#[serde(default)]`), plus `SwarmRunRequest::resolved_lanes_for_mode(&self) -> Vec<CursorLane>`.
- **`QuickTask` & Built-Ins**:
  ```rust
  pub struct QuickTask {
      pub id: String,
      pub title: String,
      pub subtitle: String,
      pub icon: String, // "youtube" | "chrome" | "github" | "custom"
      pub url: Option<String>,
      pub prompt_template: Option<String>,
      pub app_name: Option<String>,
      pub builtin: bool,
  }
  pub fn builtin_quick_tasks() -> Vec<QuickTask>; // YouTube, Chrome, GitHub matching image_4.png
  pub fn encode_url_query_component(raw: &str) -> String;
  ```
  - `QuickTask::resolve_url(&self, query: &str) -> Option<String>` (substitutes `{query}` or falls back to origin root `https://www.youtube.com` when `query` is empty).
  - `QuickTask::resolve_prompt(&self, query: &str) -> Option<String>`.
- **Prompt & Voice Contracts**:
  - `VoiceState`: `Idle`, `Listening { rms: f32, partial_text: String }`, `Transcribing`, `Error(String)` (with `.is_listening()`, `.rms()`, `.partial_text()`).
  - `PromptRouteKind`: `InstantLocal`, `EmergencyStop`, `QueuedForBrain`.
  - `PromptSubmitRequest { text, mode: Option<OperatingMode>, quick_task_id: Option<String>, from_voice: bool }`.
  - `PromptSubmitResult { ok, route: PromptRouteKind, mode: OperatingMode, handled_instantly: bool, elapsed_ms: u64, summary: String, queued_prompt_id: Option<String>, error: Option<String> }`.
- **Extended `CursorState` & `CursorVisual`**:
  - `CursorState::Listening`, `CursorState::Thinking` added alongside `Docked`, `Launching`, `Moving`, `Acting`, `Waiting`, `Auditing`, `Returning`, `Paused`, `Error`.
  - `CursorVisual` now carries `listening_rms: f32`, `thinking_shimmer: bool`, `thinking_shimmer_phase: f32`, and `actuation_ready: bool`.
- **Extended `IpcCommand` & `IpcResponse`**:
  - New `IpcCommand`s: `SetMode { mode }`, `SubmitPrompt(PromptSubmitRequest)`, `TogglePromptBar`, `ToggleDrawer`, `AddCustomTask(QuickTask)`, `RemoveCustomTask { id }`, `ListQuickTasks`, `ToggleVoice`.
  - New `IpcResponse`s: `ModeChanged { mode }`, `PromptSubmitted(PromptSubmitResult)`, `QuickTasks { tasks }`, `Voice { state, voice_enabled }`.

### 2.3 `crate::config` (`src/config.rs`)
- `default_config_path() -> PathBuf` (`%APPDATA%\Aether\config.json` on Windows, `~/.config/aether/config.json` on Linux, or `AETHER_CONFIG_PATH`).
- `AetherConfig { mode: OperatingMode, prompt_bar_pos: Option<(i32, i32)>, custom_tasks: Vec<QuickTask>, voice_enabled: bool, ptt_hotkey: String, prompt_bar_visible: bool }`.
- `ConfigStore` (`Clone + Send + Sync`, atomic temp-file write + rename):
  - `ConfigStore::load_or_default() -> Self`, `load_from_path(path) -> Self`, `new_in_memory(cfg) -> Self`
  - `save(&self) -> Result<(), String>`, `snapshot(&self) -> AetherConfig`
  - `mode(&self) -> OperatingMode`, `set_mode(&self, mode) -> Result<AetherConfig, String>`
  - `prompt_bar_pos(&self) -> Option<(i32, i32)>`, `set_prompt_bar_pos(&self, pos) -> Result<AetherConfig, String>`
  - `prompt_bar_visible(&self) -> bool`, `toggle_prompt_bar_visible(&self) -> Result<bool, String>`
  - `voice_enabled(&self) -> bool`, `set_voice_enabled(&self, enabled)`, `toggle_voice(&self) -> Result<bool, String>`
  - `ptt_hotkey(&self) -> String`, `set_ptt_hotkey(&self, hotkey)`
  - `all_quick_tasks(&self) -> Vec<QuickTask>`, `custom_tasks(&self) -> Vec<QuickTask>`
  - `add_custom_task(&self, task: QuickTask) -> Result<Vec<QuickTask>, String>`
  - `remove_custom_task(&self, id: &str) -> Result<bool, String>` (protects built-ins `"youtube"`, `"chrome"`, `"github"`).

### 2.4 `crate::instant` (`src/instant.rs`)
- `pub fn is_stop_command(text: &str) -> bool` — `<0.01ms` multilingual stop detector (`"stop"`, `"cancel"`, `"abort"`, `"halt"`, `"ruk jao"`, `"bas"`, `"arrete"`, `"arrête"`, `"stopp"`, `"ruko"`, `"band karo"`, `"para"`, `"रुको"`, `"停止"`) with false-positive immunity on `"click Cancel"` and search queries.
- `pub fn try_route_instant(text: &str, ui_elements: &[UiElement], memory: &SessionMemory, custom_tasks: &[QuickTask]) -> Option<InstantRoute>`:
  - Returns `InstantRoute::EmergencyStop { reason }`, `InstantRoute::FocusOrOpen(FocusOrOpenRequest)`, `InstantRoute::QuickTaskPrompt { task_id, expanded_prompt }`, or `InstantRoute::Actions { actions, summary, uia_element_id }`.
  - Handles YouTube/Chrome/GitHub/custom `QuickTask` searches & opens, bare URLs/domains & desktop apps, scroll/page/zoom/tab/back/forward/copy/paste/undo/redo/save/find/play-pause hotkeys (all VK names verified against `platform::input::vk_from_name`), unambiguous single-match UIA control clicks (`uia_element_id: Some(id)`), and `"again"` / `"do that again"` / `"a little more"`.

### 2.5 `crate::physics` (`src/physics.rs`)
- `PhysicsEngine::new_with_mode(screen_w, screen_h, mode: OperatingMode) -> Self` and `PhysicsEngine::shared_with_mode(w, h, mode) -> SharedPhysics`.
- `engine.set_mode(mode: OperatingMode)` / `engine.mode() -> OperatingMode`:
  - `Skydive`: `75ms` upward-arc Bézier swoop, `omega = 74.0`, `95ms` dock return, coalesces strictly onto slot `0`, `recommended_launch_wait_ms(0) == 44ms` (`58%` overlap!).
  - `Burst`: `65ms` staggered fan-out (`slot * 10ms` ripple), `omega = 72.0`, `105ms` return.
  - `Team`: `110ms` role-differentiated specialist corridors, `omega = 62.0`, `120ms` return.
- `engine.set_listening_rms(rms: f32)` / `engine.listening_rms() -> f32` (`0.0..=1.0`).
- `engine.set_thinking_shimmer(active: bool)` / `engine.thinking_shimmer() -> bool` / `engine.thinking_shimmer_phase() -> f32` (`1.10s` cycle).
- `OverlayFrame` now includes `mode`, `listening_rms`, `thinking_shimmer`, and `thinking_shimmer_phase`.

---

## 3. Wave 3 Builder Specifications

### 3.1 `v4-win-speed` (`src/platform/{capture,uia,input,hooks}.rs`)

1. **Sub-12ms Capture, WIC Hardware JPEG, Blackout & `ChangeGate` (`src/platform/capture.rs`)**:
   - **Persistent Capture Pool**: Keep a persistent free-threaded `Windows.Graphics.Capture` 3-buffer frame pool (or persistent `ID3D11Device` + `IDXGIOutputDuplication` handle that only re-initializes on `DXGI_ERROR_ACCESS_LOST` / resolution change) with GDI `BitBlt` fallback so `aether_observe` never cold-starts D3D11 per call.
   - **Pre-JPEG Password Manager Blackout**: Before JPEG encoding, paint opaque `#0A0C10` rectangles over visible top-level windows belonging to password/credential processes (`1password`, `bitwarden`, `keepass`, `keepassxc`, `dashlane`, `lastpass`, `protonpass`, `credentialuibroker`).
   - **Win32 WIC Native JPEG Encoder**: Encode RGB/BGRA buffers via `IWICImagingFactory` (`CLSID_WICImagingFactory`, `GUID_ContainerFormatJpeg`, `ImageQuality = quality / 100.0`) on Windows, keeping the `image` crate JPEG path for `#[cfg(not(windows))]` tests.
   - **3-Stage `ChangeGate` & `smart_settle`**:
     - `pub struct ChangeGate` + `pub fn frames_meaningfully_differ(...) -> bool`: Stage 1 fast checksum/byte check -> Stage 2 `96x60` luma thumbnail -> Stage 3 `4x4` cell delta ignoring single blinking text carets (`<= 4x48 px`) and steady churn cells.
     - `pub async fn smart_settle(observer: &DesktopObserver, target_rect: Option<ScreenRect>, quiet_ms: u64, max_wait_ms: u64) -> u64`: waits for initial visual reaction + `180..300 ms` quiet window (capped at `max_wait_ms`, e.g., `900 ms`), scoped to `target_rect` in `Team` mode so Cursor B's window motion never delays Cursor A!

2. **Single-Roundtrip Cached UIA & Zero-Mouse-Steal Actuation (`src/platform/uia.rs`)**:
   - Configure `IUIAutomation2` (`CUIAutomation8` fallback `CUIAutomation`) with `SetConnectionTimeout(2000)` and `SetTransactionTimeout(2000)` so hung windows never stall `aether_observe`.
   - Use `ElementFromHandleBuildCache` (`TreeScope_Subtree` + `ControlViewCondition`) caching `Name`, `ControlType`, `AutomationId`, `BoundingRectangle`, `IsEnabled`, `HasKeyboardFocus`, `IsOffscreen`, and `IsPassword` in **one cross-process COM call**.
   - **Fail-Closed `IsPassword` Guard**: Never read `ValuePattern` from, or auto-type blindly into, an element with `IsPassword == true` unless explicitly user-targeted.
   - **Cached Element Handle Map & Direct Background Actuation**:
     - Retain the latest observe pass's `(id -> ElementActionTarget)` in `DesktopObserver` (`Arc<Mutex<...>>`) and expose:
       - `pub fn try_uia_invoke(&self, element_id: usize) -> Result<bool, String>` (`InvokePattern::Invoke`, `TogglePattern::Toggle`, `SelectionItemPattern::Select`, or `ExpandCollapsePattern`, with `PostMessageW(BM_CLICK)` fallback).
       - `pub fn try_uia_set_value(&self, element_id: usize, text: &str) -> Result<bool, String>` (`ValuePattern::SetValue`).
       - `pub fn try_uia_invoke_at_norm(&self, norm_x: u16, norm_y: u16) -> Result<bool, String>` (hit-test cached non-password actionable control within small radius for `Burst`/`Team` zero-mouse-steal clicks!).

3. **Hardened `SendInput` & PTT Hook (`src/platform/input.rs`, `src/platform/hooks.rs`)**:
   - **`input.rs`**:
     - Check `GetAsyncKeyState` for physical user-held modifiers (`Ctrl`, `Alt`, `Shift`, `Win`) before synthesizing conflicting chords (briefly wait up to `120ms` or abort safely if user is actively typing).
     - Win11 Notepad (`RichEditD2DPT`) safe Unicode typing: pace `KEYEVENTF_UNICODE` at `1 char` per `SendInput` with `12..15ms` gap for strings `<= 48` chars, or fast clipboard/UIA `ValuePattern` path when longer.
     - Add `pub fn is_destructive_hotkey(keys: &[String]) -> bool` flagging `Alt+F4`, `Ctrl+Q`, `Shift+Delete`, `Win+R`, `Win+L` so automated waves block unconfirmed system/destructive chords.
   - **`hooks.rs`**:
     - Extend `KillSwitch` with Push-to-Talk hotkey detection (`default "Ctrl+Space"`, dynamically updatable via `set_ptt_hotkey(&self, chord: &str)`) and callbacks:
       `pub fn register_on_ptt(&self, on_press: Box<dyn Fn() + Send + Sync + 'static>, on_release: Box<dyn Fn() + Send + Sync + 'static>)`.
     - Add periodic hook-health watchdog (`hooks_lost` fail-safe): if Windows silently unhooks `WH_KEYBOARD_LL` while cursors are active, trip `KillSwitch` and release modifiers immediately.

---

### 3.2 `v4-liquid-ui` (`src/platform/{mod,dock,overlay,text,prompt_bar}.rs`)

1. **Movable Bottom-Center Liquid Glass Prompt Bar & Quick Tasks Drawer (`src/platform/prompt_bar.rs`)**:
   - Pure `tiny-skia` premultiplied RGBA surface + Win32 layered/Acrylic HWND (`UpdateLayeredWindow` with `rgba_to_bgra_in_place` R<->B swizzle!).
   - **Default Anchor & Drag Persistence**: Defaults to bottom-center above the Windows 11 taskbar (`x = (screen_w - bar_w)/2`, `y = screen_h - 136`), restoring `config.prompt_bar_pos()` on startup and saving new `(x, y)` via `config.set_prompt_bar_pos(Some((x, y)))` on drag release!
   - **Prompt Bar Controls**:
     - Left **Mode Pill** (`Skydive` cyan · `Burst` violet · `Team` emerald): click cycles `mode.next()` and dispatches UI callback / `IpcCommand::SetMode`.
     - Center **Text Input Field**: captures keyboard focus when clicked (or via tray/dock shortcut), renders crisp caret + placeholder `"Ask Aether or hold Ctrl+Space to talk…"`, and on `Enter` submits `PromptSubmitRequest`. While `VoiceState::Listening { partial_text, .. }` is active, streams live partial transcript text directly inside the bar!
     - **Mic Orb**: pulses concentric liquid-glass rings driven by `frame.listening_rms`; click toggles voice / push-to-talk.
     - **Quick Drawer Chevron / Grid Button**: opens/closes the floating **Quick Tasks Drawer** anchored cleanly above the Prompt Bar.
     - **Inline `Stop` Pill**: appears in coral `#FB7185` whenever `frame.has_active_motion || frame.thinking_shimmer`, triggering immediate `<1ms` emergency stop on click.
   - **Quick Tasks Drawer (`image_4.png` fidelity)**:
     - Renders the 3 built-in task cards (`YouTube` / `Search on YouTube`, `Chrome` / `Search on Chrome`, `GitHub` / `Search on GitHub` with crisp vector icons) + any user `custom_tasks` from `ConfigStore::all_quick_tasks()`.
     - Clicking a task card either runs it immediately with the current Prompt Bar query text (if non-empty) or pre-fills/focuses the Prompt Bar scoped to `quick_task_id` (`"Search on YouTube…"`), plus a clean `+ Custom Task` quick-add row and `×` remove button on non-builtin cards.

2. **Overlay & Dock v4.0 Visual Upgrades (`src/platform/overlay.rs`, `src/platform/dock.rs`)**:
   - **`overlay.rs`**:
     - When `cursor.listening_rms > 0.01`, render 2 concentric translucent Ice Cyan/Mint mic-reactive rings around the cursor tip (`radius = 18.0 + rms * 26.0`).
     - When `cursor.thinking_shimmer` is `true`, sweep a `1.1s` diagonal specular glass shimmer band across the cursor badge (`cursor.thinking_shimmer_phase` in `0.0..=1.0`).
   - **`dock.rs` Cleanup (per `v4-cleanup` `#48`)**:
     - Remove obsolete `"Test Burst (1.5s)"`, main-popover `"Quit Aether"` button, and `"Antigravity MCP + SKILL ready ✓"` status string from the right-side dock popover (keep `Quit` strictly in the right-click system tray menu!).
     - Replace popover actions with clean v4.0 controls: `Mode: Skydive | Burst | Team` switcher, `Toggle Prompt Bar`, `Quick Tasks`, and `Voice: Ctrl+Space`.
   - **`GlassEngineHandle` Extensions (`src/platform/dock.rs` & `src/platform/mod.rs`)**:
     - Keep existing `GlassEngineHandle::spawn(...)` working for existing tests, and add `GlassEngineHandle::spawn_v4(...)` (or builder/setter methods `attach_config(&self, config: ConfigStore)`, `set_voice_state(&self, state: VoiceState)`, `toggle_prompt_bar(&self)`, `toggle_drawer(&self)`, `register_on_ui_command(...)`) so `v4-bridge` connects UI events cleanly without breaking existing `ipc.rs` tests!

---

### 3.3 `v4-voice-prompt` (`src/voice/{mod,mic,vad,early,stt}.rs`)

1. **Zero-Cost, Zero-API-Key Windows 11 Voice Architecture**:
   - Must add **zero external heavy crates** (uses only `std`, `tokio`, `tracing`, `serde_json`, and `windows 0.58` `Win32_Media_Audio` + `Media_SpeechRecognition` + `Win32_Media_Speech`).
   - **`src/voice/mic.rs`**:
     - Captures `16,000 Hz`, `16-bit signed PCM mono` in `30 ms` (`480`-sample) chunks via Win32 `waveInOpen` / WASAPI (`#[cfg(windows)]`) and computes Freefall's perceptual RMS level:
       `db = 20.0 * (rms / 32768.0).max(1e-6).log10(); level = ((db + 50.0) / 50.0).clamp(0.0, 1.0)`.
   - **`src/voice/vad.rs`**:
     - Pure-Rust port of Freefall's MIT `EnergyVAD`: adaptive floor `noise_db = 0.95 * noise_db + 0.05 * db`, `margin_db = 12.0`, `min_db = -45.0`, `start_ms = 90`, `hangover_ms = 500`, 10-frame (`300 ms`) pre-roll ring buffer, and **Noise Escape** (`noise_escape_ms = 750`, `noise_escape_db = 10.0`, `noise_steady_db = 6.0`) so steady fan/AC hum never hangs an utterance.
   - **`src/voice/early.rs`**:
     - Speculative `EarlyTranscriber`: triggers draft transcription after `250 ms` of trailing quiet while PTT is still held; invalidates draft if trailing speech resumes (`after_margin_db = 6.0`, `after_min_db = -52.0 dBFS`); scrubs `[BLANK_AUDIO]`, `[Silence]`, `(coughing)`, `♪`.
   - **`src/voice/stt.rs`**:
     - `pub trait VoiceStt: Send + Sync`:
       - **Tier 1 (Default, 0 MB download, \$0)**: WinRT `Windows.Media.SpeechRecognition.SpeechRecognizer` streaming live partial hypotheses (`HypothesisGenerated`) + final transcript (`RecognizeAsync` / `ContinuousRecognitionSession`), with Win32 SAPI 5.4 fallback if WinRT speech privacy toggle is off.
       - **Tier 2 (Auto-Detected Pro Local, \$0)**: Loopback `whisper.cpp` `whisper-server` at `http://127.0.0.1:8178/v1/audio/transcriptions` (strict loopback `127.0.0.1` check, multipart WAV upload of captured `16 kHz` PCM16 buffer, `400ms` connect probe cached).
       - **Non-Windows Mock (`#[cfg(not(windows))]`)**: Deterministic injectable transcript queue so unit tests verify PTT press -> live RMS -> partial caption -> release -> `EarlyTranscriber` -> final transcript dispatch on Linux!
   - **`src/voice/mod.rs` (`VoiceEngine`)**:
     ```rust
     #[derive(Clone)]
     pub struct VoiceEngine { /* shared VoiceState + PTT active atomic + task handle */ }

     impl VoiceEngine {
         pub fn new(
             config: ConfigStore,
             physics: SharedPhysics,
             on_transcript: Arc<dyn Fn(PromptSubmitRequest) + Send + Sync + 'static>,
         ) -> Self;
         pub fn state(&self) -> VoiceState;
         pub fn begin_ptt(&self);
         pub fn end_ptt(&self);
         pub fn toggle_listening(&self) -> VoiceState;
         pub fn shutdown(&self);
     }
     ```

---

### 3.4 `v4-bridge` (`src/{main,ipc,mcp,installer}.rs`)

1. **`AppState` & Startup Wiring (`src/main.rs`, `src/ipc.rs`)**:
   - Declare `pub mod voice;` in `src/main.rs`.
   - Add `pub config: ConfigStore`, `pub voice: VoiceEngine`, and `pub pending_prompts: Arc<Mutex<VecDeque<PromptSubmitRequest>>>` (plus cached last `Vec<UiElement>` from `ObserveResult`) to `AppState`.
   - On daemon startup: load `ConfigStore::load_or_default()`, initialize `PhysicsEngine::shared_with_mode(w, h, config.mode())`, bind `KillSwitch::register_on_ptt` (`config.ptt_hotkey()`) -> `voice.begin_ptt()` / `voice.end_ptt()`, and connect `GlassEngineHandle` UI commands directly to `dispatch_ipc_command`.

2. **End-to-End `<10ms` Prompt & Voice Router (`IpcCommand::SubmitPrompt`)**:
   - Resolve `active_mode = req.mode.unwrap_or_else(|| state.config.mode())`.
   - If `req.quick_task_id` is `Some(id)`, resolve the matching `QuickTask` from `state.config.all_quick_tasks()` first (`resolve_url(&req.text)` -> `FocusOrOpen`, or `resolve_prompt(&req.text)`).
   - Otherwise call `crate::instant::try_route_instant(&req.text, &cached_uia, &state.memory, &state.config.custom_tasks())`:
     - `Some(InstantRoute::EmergencyStop { reason })` -> `state.emergency_stop(&reason)` (`<1ms`, `PromptRouteKind::EmergencyStop`).
     - `Some(InstantRoute::FocusOrOpen(f_req))` -> execute `WindowController::focus_or_open` immediately (`0` tokens, `PromptRouteKind::InstantLocal`).
     - `Some(InstantRoute::Actions { actions, summary, uia_element_id })` -> if `uia_element_id` is `Some(id)` and `state.observer.try_uia_invoke(id)` succeeds, emit `75ms` `Skydive` swoop + click shockwave concurrently (`<10ms` perceived!); otherwise execute `actions` on `Skydive` slot `0` (`PromptRouteKind::InstantLocal`).
     - `None` or `Some(InstantRoute::QuickTaskPrompt { .. })` -> set `physics.set_thinking_shimmer(true)` + push into `state.pending_prompts` (`PromptRouteKind::QueuedForBrain`) so Antigravity MCP consumes it!

3. **Mode-Aware `SwarmExecutor` (`Skydive`, `Burst`, `Team`) & MCP Updates (`src/ipc.rs`, `src/mcp.rs`)**:
   - Sync `eng.set_mode(effective_mode)` at the start of `SwarmExecutor::execute` (clearing `thinking_shimmer` once cursor movement starts) unless the caller explicitly passed `PaceMode::Smooth` coach demo override without setting `mode`.
   - Use `eng.recommended_launch_wait_ms(visual_slot)` (`44ms` overlapping actuation in `Skydive` & `Burst`!) instead of sleeping the full `150ms` launch duration before clicking!
   - In **`Burst`** (`2..=8` lanes) and **`Team`** (`2..=6` lanes): when a `Click` or `TypeText` targets a cached non-password UIA element (`observer.try_uia_invoke_at_norm` / `try_uia_set_value`), execute via UIA **without locking `PhysicalInputArbiter`**, allowing multiple cursors across 1 or 2+ windows to act **truly in parallel on the same millisecond**!
   - Expose `mode` (`"skydive" | "burst" | "team"`) cleanly in `src/mcp.rs`'s `aether_swarm_run` JSON schema and surface any queued Prompt Bar / Voice requests inside `aether_status` & `aether_observe` so Antigravity responds to live user voice/bar prompts seamlessly.
