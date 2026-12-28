# Freefall vs. Aether v3.0 — Deep Technical Teardown & v4.0 Blueprint

**Analyzed Reference**: `github.com/walidboulanouar/freefall` (v0.3.1, MIT License)  
**Target Codebase**: Aether v3.0.0 Pure Native Rust (`/home/antigravity/aether/`, `2.81 MB` `Aether.exe`)  
**Audience**: Aether v4.0 Rust Architects & Builders (`Skydive`, `Burst`, `Team`, and Zero-Cost Live Voice)

---

## 1. Executive Architecture Teardown: `walidboulanouar/freefall`

Freefall positions itself as *"the #1 open-source alternative to OpenAI Skydive. Talk, it clicks."* Despite being Mac-first (SwiftUI app in `app/`), its repository contains a surprisingly mature **multi-crate Rust workspace** (`clients/`) including a production-grade **Windows Win32/WinRT Rust client** (`clients/windows/`), a Rust port of its safety gate (`clients/brain/gate/`), and a Python orchestration brain (`src/freefall/`).

### 1.1 Repository & Component Map

| Freefall Subsystem | Location in `walidboulanouar/freefall` | Language / Stack | Key Engineering Insights |
| :--- | :--- | :--- | :--- |
| **Python Brain & Planner Loop** | `src/freefall/brain/loop.py`, `settle.py`, `prompt.py` | Python 3.11+ (`asyncio`, `httpx`) | Line-by-line streaming command execution; event-driven `ActOrWait` frame settling; prompt-cache-friendly prefix reuse (`80%` prefix kept). |
| **Zero-Model Instant Grammar** | `src/freefall/instant.py` | Python regex + UIA table matcher | Bypasses the LLM entirely for scroll, page up/down, zoom, tab switch, browser shortcuts, key chords, click-at-pointer, `open <app/url>`, repeat (`again` / `a little more`), and **unique named UIA button clicks** (`"click Save"` -> `press #N`). Runs in **4–24 ms p50** (`0` model calls). |
| **Voice, VAD & Speculative STT** | `src/freefall/audio/vad.py`, `early.py`, `utterance.py`, `local_speech.py`, `stt.py` | Python + ONNX Runtime (`onnx-asr`) / `whisper.cpp` loopback | Pure-arithmetic `EnergyVAD` with **Noise Escape** (handles steady fans/AC), **Speculative `EarlyTranscriber`** (starts STT during the 250 ms trailing pause *before* PTT release), multilingual `is_stop()` kill words, and pinned SHA-256 open ONNX models (`parakeet:v3`, `canary:180m-flash`, `whisper:small`, `whisper:turbo`). |
| **Windows Native Rust Client** | `clients/windows/src/win/{capture,jpeg,ax,input,monitor}.rs`, `keys.rs` | Rust (`windows = 0.62.2`) | Persistent `Windows.Graphics.Capture` 3-buffer pool, **Win32 WIC native JPEG encoder** (0 external JPEG crates), single-roundtrip `ElementFromHandleBuildCache` UIA, **zero-mouse-steal Background mode** via UIA patterns + `PostMessageW` + readback verify, `IUIAutomation2` 2s timeouts, `dwExtraInfo`-tagged `SendInput` with per-char `TypingWatch`, fail-safe `WH_KEYBOARD_LL`+`WH_MOUSE_LL`. |
| **Privacy & Safety Gate** | `clients/core/src/privacy.rs`, `clients/brain/gate/src/rules.rs` | Rust (MIT) | Pre-JPEG **password manager blackout** (`1Password`, `Bitwarden`, `KeePassXC`, `Dashlane`, `LastPass`, `Proton Pass`, `CredentialUIBroker`, `Credential Manager`), Z-order occlusion math (`visible_parts`), hard deny/confirm rules (`Alt+F4`, `Ctrl+W`, `Shift+Del`, `Win+R`, `Win+L`). |
| **Companion Overlay & Flight** | `app/Sources/FreefallClient/UI/{Flight,BuddyViews,Theme}.swift` | SwiftUI / CoreGraphics | Upward-arcing quadratic Bézier flight (`easeInOutCubic`), 7 explicit visual states (`idle`, `listening` with live mic-RMS rings, `thinking` with 1.1 s diagonal shimmer band, `working`, `waiting`, `paused`, `error`, `done` burst), inline `Stop` pill next to cursor. |
| **Benchmarks & Telemetry** | `BENCHMARKS.md`, `benchmarks/*.json`, `src/freefall/clock.py` | Six-clock JSONL telemetry | Measures every millisecond across 6 clocks (`endpoint`, `feedback`, `pointer`, `action`, `answer`, `done`). Offline push-to-talk overhead: **4–26 ms p50** (zero-model) and **1.19 s–1.66 s p50** with real fast planner latency. |

### 1.2 Key Numbers from Freefall's `BENCHMARKS.md`

- **Instant command (`scroll`)** from PTT release to acknowledged OS input: **4–6 ms p50** (`0` model calls, `0` frames sent).
- **Pre-action target feedback (`pointer` clock)**: Moving visual cursor/target indicator *while* safety/planning resolves shaved **405 ms** off perceived click latency (`2435 ms -> 2030 ms p50`).
- **Pre-warmed brain/session**: Starting the backend while the user is still speaking cut first-request action latency from **2453 ms -> 917 ms p50** (`-1536 ms`).
- **Busy-screen churn suppression (`settle.py` + `gate.py`)**: Ignoring blinking text carets (`<= 4x48 px`) and repeating animated regions (`churn_areas`) cut redundant model frames from **7.7 -> 5.0 frames/run** (35% reduction).
- **Noise Escape VAD (`vad.py`)**: Eliminated 100% (`30/30 -> 0/30`) of hung voice utterances under steady fan noise, closing reliably at **820 ms p50** with `0/30` early cutoffs.
- **Windows 11 Notepad `SendInput` pacing (`clients/windows/src/keys.rs` #939)**: Discovered empirically that bursting `KEYEVENTF_UNICODE` into Win11 Notepad (`RichEditD2DPT`) drops/repeats characters (`3/10` pass in single batch), whereas `1 char` per `SendInput` call with `TYPE_GAP_MS = 15 ms` (or UIA `ValuePattern.SetValue` / clipboard paste for long text) is **30/30 exact**.

---

## 2. Side-by-Side Comparison: Freefall v0.3.1 vs. Aether v3.0.0

### 2.1 Architecture & Capabilities Matrix

| Dimension | Freefall v0.3.1 (`walidboulanouar/freefall`) | Aether v3.0.0 (`/home/antigravity/aether/`) | Winner & Why |
| :--- | :--- | :--- | :--- |
| **Binary & Runtime Footprint** | Two-process split: Python 3.11+ `.venv` brain + Rust `freefall-windows.exe` CLI + MSI installer (Windows has **no GUI overlay yet**). | **Single `2.81 MB` Pure Native Rust `Aether.exe`** (`1.34 MB` zip). Zero Python runtime, zero DLLs, instant cold start. | **Aether v3.0** (dramatically lighter, single-file native Windows 11 app). |
| **AI Brain & Cost** | Requires paid API keys (OpenAI/Anthropic/Gemini/OpenRouter) or external Codex CLI/Ollama setup. | **Antigravity IDE MCP native** (`Stdio` + Streamable HTTP on `127.0.0.1:47821`) — **zero paid API keys**, full IDE context & multi-turn `SessionMemory`. | **Aether v3.0** (zero-key Antigravity symbiosis). |
| **1-Cursor Speed (`Skydive`)** | **4–26 ms** instant local commands, persistent WGC frame stream, WIC JPEG, cached UIA subtree, background UIA `InvokePattern` / `PostMessageW`, line-by-line streaming. | Re-creates D3D11 + `DuplicateOutput` on **every** `aether_observe` (80–200 ms timeout risk), CPU `image` crate JPEG, per-node UIA COM walk (up to 1500 ms), mandatory dock launch wait (`110–150 ms`) before every first click, no instant local command bypass. | **Freefall** (much lower per-step capture/UIA/dispatch latency). |
| **Multi-Cursor Parallelism** | Strictly **1 single cursor** (Mac companion only; Windows has no visual cursor overlay at all). | **1..=8 concurrent Liquid Glass cursors** (`PhysicsEngine`, `SwarmExecutor`) with 120fps critically damped springs, alternating cubic Bézier fan-out, micro-sliced `PhysicalInputArbiter`, and parallel non-GUI lanes (`FlBeat`, `FlMidi`). | **Aether v3.0** (unique category advantage for `Burst` & `Team` modes). |
| **Visual Polish (Windows 11)** | Windows preview is CLI-only (no overlay, no dock, no prompt bar, no animations). Mac has SwiftUI companion. | **120fps `tiny-skia` Liquid Glass** click-through overlay (`WDA_EXCLUDEFROMCAPTURE`, `0.0%` idle CPU `SW_HIDE`), DWM Acrylic right-side dock, 14-pt tapered trails, 180 ms dual-ring shockwaves, Coach annotations. | **Aether v3.0** on Windows; **Freefall** has better state-specific cursor cues (`listening` mic rings, `thinking` shimmer, inline `Stop` pill). |
| **Voice Control & STT** | Full PTT (`Ctrl+Space`), `EnergyVAD` + Noise Escape, speculative `EarlyTranscriber`, live mic-level rings, 4 pinned offline ONNX models + `whisper.cpp` loopback, multilingual `is_stop()`. | **None in v3.0** (no microphone capture, no VAD, no PTT hotkey, no STT). | **Freefall** (complete, battle-tested voice architecture). |
| **Windows UIA & Background Input** | Single-call `ElementFromHandleBuildCache`, `CUIAutomation8` 2s timeouts, zero-mouse-steal `Invoke`/`Toggle`/`Select`/`SetValue` + `PostMessageW` + `verify_typed` readback, `CoreWindow` Store app unwrap. | Read-only UIA (`ElementFromHandle` + BFS node-by-node COM calls), foreground `SendInput` only (always moves physical mouse), no password-field `IsPassword` fail-closed guard. | **Freefall** (far faster UIA and true non-intrusive Background actuation). |
| **Screen Capture & Change Gate** | Persistent `Windows.Graphics.Capture` 3-buffer free-threaded pool + WIC JPEG + 3-stage `ChangeGate` (byte-eq -> 96x60 thumb -> 4x4 cell diff ignoring 4x48 blinking caret) + password-manager blackout. | Fresh `DXGI` device per call + `GDI BitBlt` fallback + Rust `image` JPEG encoder; no frame ring, no dirty-rect change gating, no password-manager blackout. | **Freefall** (eliminates capture cold-start & redundant frames, protects secrets). |
| **Safety & Hooks** | `WH_KEYBOARD_LL` + `WH_MOUSE_LL` with fail-safe `hooks_lost` kill, `dwExtraInfo` tagging, per-char `TypingWatch`, modifier-held guard, Rust `gate` crate (`Alt+F4`/`Ctrl+W`/`Shift+Del`/`Win+R`/`Win+L` confirm). | `WH_KEYBOARD_LL` + `WH_MOUSE_LL` (`Esc × 2` in 450 ms, `>24px` user yield, `AETHER_EXTRA_INFO` tagging). Lacks hook-loss fail-safe, modifier-held guard, destructive-hotkey confirmation gate, and password-manager blackout. | **Freefall** (deeper defense-in-depth); Aether's `<1ms` atomic hook foundation is already solid. |
| **Window Reuse & App Bridges** | Basic `open "Name"`; no DAW or domain-specific bridges. | Smart `WindowController::focus_or_open` (never spawns duplicate Chrome/FL windows), `SessionMemory`, and **0-token Pure-Rust FL Studio MIDI/Piano Roll + WinMM CC bridge** (`fl_studio.rs`). | **Aether v3.0** (zero-token creative/DAW superpowers + smart window deduplication). |

### 2.2 Where Freefall Beats Aether v3.0 (Top Gaps to Close in v4.0)

1. **Zero-Latency Instant Command Grammar (`instant.py`)**: Aether currently routes *every* command (even `"scroll down"`, `"next tab"`, `"reload"`, `"click Save"`, `"open github.com"`) through Antigravity MCP round-trips. Freefall executes 20+ everyday commands + unique named UIA button presses in **<10 ms locally with 0 LLM tokens**.
2. **Persistent Capture + Hardware WIC JPEG + Change-Gated Settling (`capture.rs`, `jpeg.rs`, `gate.py`, `settle.py`)**: Aether's `capture_dxgi_rgb()` creates a brand-new `IDXGIFactory1` + `ID3D11Device` + `DuplicateOutput` on every single `aether_observe` call and waits 80–200 ms for a frame! Keeping a persistent D3D11/WGC capture pool + encoding via Windows' built-in `IWICImagingFactory` (`jpeg.rs`) drops capture+encode from ~150–250 ms to **<12 ms**, while `ChangeGate` + `ActOrWait` replaces arbitrary `Wait { duration_ms }` sleeps with instant post-action reaction detection.
3. **Single-Roundtrip Cached UIA + Zero-Mouse-Steal Actuation (`ax.rs`, `input.rs`)**: Aether's `inspect_foreground_uia_mta()` issues individual cross-process COM calls per element; Freefall uses `ElementFromHandleBuildCache` (`TreeScope_Subtree` + `ControlViewCondition`) with `CUIAutomation8` `2000 ms` timeouts—**5x–15x faster** on Electron/Chrome/VS Code trees—and invokes `InvokePattern`/`ValuePattern`/`TogglePattern`/`SelectionItemPattern` directly without even moving the OS mouse!
4. **Speculative Zero-Cost Voice Pipeline (`vad.py`, `early.py`, `utterance.py`, `local_speech.py`)**: Aether has zero voice input today. Freefall proves how to make push-to-talk feel *instant*: 30 ms PCM16 frames -> `EnergyVAD` with Noise Escape -> `EarlyTranscriber` during the 250 ms pre-release pause -> instant multilingual `is_stop()` intercept -> instant local command router -> Antigravity dispatch.
5. **Windows Input Hardening & Privacy (`keys.rs`, `privacy.rs`, `rules.rs`, `monitor.rs`)**:
   - Password manager window blackout before JPEG encoding (`black_out()`).
   - `IsPassword` fail-closed check before reading/typing in UIA.
   - `GetAsyncKeyState` user-modifier guard so `SendInput` never collides with a key the user is holding.
   - Win11 Notepad (`RichEditD2DPT`) safe typing pacing / UIA `ValuePattern` / clipboard paste fast-path.
   - Destructive shortcut gate (`Alt+F4`, `Ctrl+W`, `Ctrl+Q`, `Shift+Delete`, `Win+R`, `Win+L`).
6. **Expressive Companion Feedback (`BuddyViews.swift`, `Flight.swift`)**: Live mic-RMS concentric listening rings around the cursor/bar, 1.1 s diagonal thinking shimmer while Antigravity plans, upward-arcing quadratic Bézier Skydive flight, and an always-reachable inline `Stop` pill alongside `Esc × 2`.

### 2.3 Where Aether v3.0 Already Dominates Freefall (Preserve & Amplify in v4.0)

1. **Single `2.81 MB` Native Rust Windows 11 Executable**: No Python `.venv`, no Node, no 120 MB Electron/ONNX bloat inside the base binary. Keep `Aether.exe` under `5 MB`!
2. **Zero-API-Key Antigravity MCP Brain**: Both Stdio (`Aether.exe --mcp`) and Streamable HTTP (`POST 127.0.0.1:47821/mcp`) work out-of-the-box with Antigravity IDE + `SKILL.md`—no OpenRouter/OpenAI keys required.
3. **True Multi-Cursor Engine (`1..=8` Concurrent Lanes)**: Freefall cannot run `Burst` or `Team` workflows at all. Aether's 120fps `PhysicsEngine` + `SwarmExecutor` + `PhysicalInputArbiter` is a massive differentiator.
4. **Native Windows 11 Liquid Glass Overlay & Dock**: Freefall has zero Windows overlay/GUI. Aether already ships `tiny-skia` + `UpdateLayeredWindow` + `WDA_EXCLUDEFROMCAPTURE` + DWM Acrylic + `0.0%` idle CPU `SW_HIDE`.
5. **Pure-Rust 0-Token FL Studio Bridge**: Embedded `device_AetherBridge.py` + `aether_apply.pyscript`, SMF Type 0/1 MIDI writer, WinMM `midiOutShortMsg` CC fast-path, and 6-genre scale-locked beat engine.
6. **Context-Aware Window Reuse (`WindowController::focus_or_open`) & `SessionMemory`**: Prevents duplicate Chrome/FL windows and maintains structured cross-turn app/URL/beat context.

---

## 3. Actionable Copy / Adapt / Enhance Blueprint for Aether v4.0 Rust Builders

All Freefall source code is **MIT licensed** (`Copyright (c) 2026 Freefall contributors`). NVIDIA Parakeet/Canary weights are **CC BY 4.0**; Whisper weights are **MIT** (`ggml-org/whisper.cpp`, `onnx-community`). Where we port Freefall algorithms/constants directly into Rust, keep a brief MIT attribution comment in the module header.

### 3.1 Master Copy / Adapt / Enhance Matrix

| Feature / Asset | Freefall Reference | Action | Exact Target in Aether v4.0 (`src/`) | Target Mode(s) | Expected Gain |
| :--- | :--- | :--- | :--- | :--- | :--- |
| **1. Zero-Model Instant Command Router** | `src/freefall/instant.py` (scroll, page, zoom, tab, browser shortcuts, `click`, `type`, `open <app/url>`, `again`, `click <UIA button>`) | **ADAPT & ENHANCE** | New `src/instant.rs` (pure Rust, zero regex bloat or tiny compiled matcher, integrated with `DesktopObserver` UIA + `WindowController::focus_or_open` + Quick Drawer shortcuts) | `Skydive`, `Live Voice`, Prompt Bar | **<10 ms** local execution (0 LLM tokens, 0 MCP round-trip) for 40–60% of voice/prompt commands. |
| **2. Persistent WGC / DXGI Stream + WIC JPEG** | `clients/windows/src/win/capture.rs` (3-buffer free-threaded WGC) + `jpeg.rs` (`IWICImagingFactory`, quality `0.70`) | **COPY & ADAPT** | `src/platform/capture.rs` (keep persistent `WinCapture` stream + WIC JPEG encoder; keep GDI `BitBlt` fallback for headless CI) | `Skydive`, `Burst`, `Team` | Cuts `aether_observe` capture+JPEG from **~150–250 ms -> <12 ms**; removes `image` JPEG bottleneck. |
| **3. 3-Stage ChangeGate + Event-Driven `ActOrWait`** | `src/freefall/capture/gate.py` (`96x60` thumb + `4x4` cell diff + `4x48` caret filter) + `brain/settle.py` (`churn_areas`, spinner detector, `QUIET_S = 300 ms`) | **ADAPT** | New `src/platform/settle.rs` + `observe_after` in `src/ipc.rs` | `Skydive`, `Burst`, `Team` | Replaces dumb `Wait { duration_ms }` sleeps with event-driven **~80–300 ms** reaction settle; ignores blinking carets & videos/tickers. |
| **4. Single-Roundtrip Cached UIA + `CUIAutomation8` Timeouts** | `clients/windows/src/win/ax.rs` (`ElementFromHandleBuildCache`, `TreeScope_Subtree`, `ControlViewCondition`) + `input.rs` (`SetConnectionTimeout(2000)`, `SetTransactionTimeout(2000)`) | **COPY & ADAPT** | `src/platform/uia.rs` | `Skydive`, `Burst`, `Team` | **5x–15x faster** UIA extraction on Chrome/VS Code/Electron; eliminates 20 s hung-window freezes. |
| **5. Zero-Mouse-Steal UIA Pattern & `PostMessageW` Actuation** | `clients/windows/src/win/ax.rs` (`InvokePattern`, `TogglePattern`, `SelectionItemPattern`, `ExpandCollapsePattern`, `ValuePattern.SetValue`) + `input.rs::background()` (`PostMessageW` + `verify_typed`) | **ADAPT & ENHANCE** | `src/platform/uia.rs` + `src/platform/input.rs` + `SwarmAction::UiaInvoke` / `UiaSetValue` | `Skydive` (background fast-path), `Burst`, **`Team`** | **Unlocks true non-conflicting multi-window `Team` mode**: Cursor A drives Chrome via UIA/`PostMessageW` while Cursor B drives VS Code or FL Studio simultaneously with **zero OS mouse contention**! |
| **6. Micro-Latency `Skydive` Cursor Physics** | `app/Sources/FreefallClient/UI/Flight.swift` (upward-arc quadratic Bézier + `easeInOutCubic` + target pre-flight while planning) | **ENHANCE** | `src/protocol.rs` (`OperatingMode::Skydive`, `Burst`, `Team`) + `src/physics.rs` | `Skydive` (default), `Burst`, `Team` | Launch `0.06–0.09s`, `move_settle_ms = 2..4 ms`, click hold `5 ms`, overlap visual flight *with* physical/UIA dispatch so 1-cursor `Skydive` feels instantaneous (<15 ms overhead). |
| **7. Action Batching & `observe_after` Smart Delta** | `src/freefall/brain/loop.py` (stream/batch up to 6 confident actions + compact `press #N` / `type #N` element refs) | **ENHANCE** | `src/protocol.rs` (`SwarmAction::ClickElement { id }`, `TypeElement { id, text }`, `SmartWait`), `src/ipc.rs`, `src/mcp.rs` | `Skydive`, `Burst`, `Team` | Cuts multi-step tasks from 4–6 MCP round-trips down to **1–2 round-trips**; clicking by UIA `#id` never misses due to DPI/scroll drift. |
| **8. Password Manager Blackout & Destructive Safety Gate** | `clients/core/src/privacy.rs` (`PASSWORD_MANAGER_APPS`, `visible_parts`, `black_out`) + `clients/brain/gate/src/rules.rs` (`WINDOWS_CLOSE_COMBOS`, `WINDOWS_CONFIRM_COMBOS`, `WINDOWS_SYSTEM_COMBOS`) | **COPY & ADAPT** | `src/platform/capture.rs` (`black_out`) + new `src/safety.rs` | All Modes | Zero secret leakage to vision models; blocks accidental `Alt+F4`/`Shift+Del`/`Win+R`/`Win+L` unless explicitly confirmed. |
| **9. Hardened `SendInput` & Hook-Loss Fail-Safe** | `clients/windows/src/keys.rs` (`MODIFIER_VKS` guard, `VkKeyScanExW`, Win11 Notepad `15 ms` pacing or clipboard/UIA fast-path) + `monitor.rs` (`ACTIVE_LOST` fail-safe) | **COPY & ADAPT** | `src/platform/input.rs`, `src/platform/hooks.rs` | All Modes | Eliminates dropped characters in Win11 Notepad/RichEdit, stops typing immediately on user keystroke, fails safe if Windows drops hooks. |
| **10. Windows-Native Zero-Cost Live Voice Pipeline** | `src/freefall/audio/{vad,early,utterance,local_speech}.py` + `Audio.swift` (`AudioLevel.level` RMS rings) | **ADAPT & ENHANCE** | New `src/voice/` (`mic.rs`, `vad.rs`, `early.rs`, `stt.rs`, `stop_words.rs`) | `Live Voice` (all 3 modes) | **Zero paid API keys**, `<50 ms` perceived STT latency via `EarlyTranscriber`, works offline with Windows built-in speech + optional local `whisper.cpp` / ONNX `parakeet:v3` / `whisper:small`, live mic rings on the movable Prompt Bar & cursor! |

---

## 4. Mode-by-Mode Engineering Prescriptions for v4.0

### 4.1 `Skydive` Mode (Default — 1 Ultra-Fast Cursor Matching/Beating ChatGPT Skydive)

To make Aether v4.0's default **1-cursor `Skydive` mode** feel faster than both OpenAI Skydive and Freefall:

1. **Zero-Latency Local Fast-Path (`src/instant.rs`)**:
   - Before waking Antigravity or capturing a screenshot, run every Prompt Bar / Voice command through `instant::match_command(text, fg_app, last_uia_table, pointer_px)`.
   - Instantly execute locally (`<10 ms`, `0` tokens):
     - Navigation & scrolling: `scroll up/down [N|page|half page]`, `again`, `a little more`, `next/prev tab`, `zoom in/out`, `go back/forward`, `reload`, `new tab`, `find`, `undo` (browser-scoped via `is_browser(fg_app)` just like Freefall's `BROWSER_ONLY` guard!).
     - App & URL launch: `open <app|folder|domain.tld>` routed straight into Aether's existing `WindowController::focus_or_open` (reuses existing Chrome/VS Code/FL Studio window instead of spawning duplicates!).
     - Named UIA controls: `"click <Button>"` / `"press <Button>"` -> if the cached UIA table has **exactly 1** enabled, visible, non-password pressable control matching `_same_name()`, execute via `UIA InvokePattern` (or fast Skydive glide + click) in **<25 ms**!
2. **Overlap Visual Flight With Actuation (Zero Artificial Blocking)**:
   - In v3.0 (`src/ipc.rs`), `animate_cursor_to()` sleeps `150 ms` (`PaceMode::Fast` launch) + `16 ms` settle + `10 ms` click hold = **176 ms** of pure sleep *before* every first click!
   - In v4.0 **`Skydive` mode**:
     - Introduce `PaceMode::Skydive` (`launch_duration_s = 0.075`, `spring_omega = 76.0`, `move_settle_ms = 2`, `click_hold_ms = 5`, `inter_action_delay_ms = 4`).
     - **Fire-and-Overlap**: Kick off the 120fps upward-arc Bézier flight (`Flight.swift` lift `min(d * 0.18, 90.0)`) and trigger `SendInput` / `UIA Invoke` at `t = 55%`–`75%` of the ultra-fast 75 ms arc (or immediately for UIA pattern calls while the cursor swoops in to show the `180 ms` liquid shockwave at the target!).
     - **Pre-Action Thinking Cue**: As soon as a prompt/voice command starts, slide Cursor 0 out from the dock (or prompt bar) with Freefall's `1.1 s` diagonal glass shimmer (`CursorState::Thinking`) so the user gets **<20 ms visual acknowledgment**.
3. **Sub-15 ms Observation (`aether_observe` + `observe_after`)**:
   - Keep a **persistent `Windows.Graphics.Capture` 3-buffer pool** (from Freefall `capture.rs`) warmed at daemon startup (with DXGI/GDI fallback). Grabbing the latest frame is a non-blocking mutex take (`<2 ms`) instead of `D3D11CreateDevice` + `DuplicateOutput` (`80–200 ms`).
   - Replace CPU `image::codecs::jpeg::JpegEncoder` with **Win32 WIC `IWICImagingFactory`** (`jpeg.rs`, quality `0.70`), encoding 1280×720 in **~3–6 ms** natively via Windows.
   - Switch UIA to **`ElementFromHandleBuildCache`** + `CUIAutomation8` `2000 ms` timeout (`ax.rs`), returning stable `#N` IDs that `SwarmAction::ClickElement { id }` and `TypeElement { id, text }` can target directly.
   - Add **`smart_settle`** (`ActOrWait` from `settle.py`): after an action batch, wait only until `ChangeGate` detects a real non-caret, non-churn frame change + `180–300 ms` quiet (capped at `1.2 s`), instead of blind `Wait { duration_ms: 800 }` calls.

### 4.2 `Burst` Mode (Rapid Multi-Cursor Parallel Execution in Seconds)

Freefall cannot do multi-cursor at all. Combining Aether v3.0's `1..=6` concurrent cursor engine with Freefall's Windows speed tricks makes `Burst` mode blisteringly fast:

1. **Zero-Stall Wave Fan-Out**:
   - Keep Aether's alternating lane curvatures (`LANE_CURVATURES`) and `Insane` springs (`omega = 68.0`, `launch = 0.09s`), launching all `N` cursors simultaneously on `t = 0`.
2. **Parallel UIA / `PostMessageW` Lanes (No Mutex Queue!)**:
   - In v3.0, every GUI action across 5 cursors queues behind `PhysicalInputArbiter`'s single `tokio::sync::Mutex` because all actions use physical `SendInput`.
   - In v4.0 **`Burst` mode**, actions targeting UIA elements (`ClickElement`, `ToggleElement`, `SetValue`) or background `PostMessageW` / `FlMidi` / `FlBeat` **bypass `PhysicalInputArbiter` completely** and fire **truly in parallel** on the same millisecond! Only raw pixel `SendInput` fallback actions acquire the `<4 ms` micro-sliced mutex.
3. **Single-Turn Batched Burst + Single `observe_after`**:
   - Antigravity sends 1 `aether_swarm_run(mode: "burst", lanes: [...], observe_after: true)` call -> all 2–6 cursors fan out, execute 10–25 actions in `<1.5s`, `ChangeGate` waits once for the UI to settle, and returns a single fresh WIC-encoded JPEG + cached UIA table.

### 4.3 `Team` Mode (2+ Coordinated Cursors Handling Distinct Sub-Tasks)

`Team` mode is where Freefall's **Background Window Binding (`TargetBinding { pid, start_time }`)** transforms Aether from visual choreography into genuine multi-window parallel work:

1. **Per-Lane Window Binding (`lane.target_app` / `target_hwnd`)**:
   - Each cursor in `Team` mode (`>= 2` cursors, e.g., **Cursor 1 "Researcher"** in Chrome + **Cursor 2 "Builder"** in VS Code / Terminal / FL Studio) binds to its own `TargetBinding(pid, process_creation_filetime)` (adapted from Freefall `privacy.rs`).
2. **True Non-Conflicting Multi-Window Execution**:
   - Because Cursor 1 can invoke Chrome/Electron/Win32 buttons and type via **UIA patterns (`InvokePattern`, `ValuePattern.SetValue`) + `PostMessageW`** (`clients/windows/src/win/input.rs::background`), while Cursor 2 operates FL Studio via `FlMidi`/`FlBeat` or VS Code via `SendInput`/UIA, **two independent sub-tasks make simultaneous real progress across two windows without fighting over `SetForegroundWindow` or OS mouse coordinates!**
   - When both lanes *do* require foreground `SendInput` (e.g., canvas drag or custom game/DAW UI without UIA), `PhysicalInputArbiter` performs an atomic save/restore window focus slice (`focus -> act -> yield`) while the other cursor shows `CursorState::Waiting` with a clear sub-task pill.
3. **Coordinated Blackboard & `other_acting` Signal**:
   - Borrow Freefall `settle.py`'s `other_acting` signal so Lane A's `ActOrWait` frame settler never mistakes Lane B's animation/window change for Lane A's app reaction (scope dirty-rect diffs to each lane's bound `target_hwnd` rect!).

### 4.4 Live Voice Control (Windows-Native Zero-Cost PTT + Live Streaming, Zero Paid API Keys)

Freefall's biggest user-facing magic is **"Hold `Ctrl+Space`, talk, release, it clicks."** Here is the exact **100% zero-cost, zero-API-key, Pure Native Rust Windows 11 voice pipeline** Aether v4.0 should build by adapting Freefall's MIT algorithms:

#### A. Audio Capture & Hotkey Trigger (`src/voice/mic.rs` + `src/platform/hooks.rs`)
- **Push-to-Talk Shortcut**: Default **`Ctrl+Space`** (configurable, matching Freefall; also supports toggle-to-talk button on the movable Prompt Bar). Detected directly inside Aether's existing `WH_KEYBOARD_LL` hook thread (`hooks.rs`) with `<1 ms` latency.
- **Native Zero-Crate Windows Mic Capture**: Use Win32 **WASAPI** (`IAudioClient` / `IAudioCaptureClient` via `windows::Win32::Media::Audio`, already in `Cargo.toml`!) or `waveInOpen` (WinMM `WAVEFORMATEX` `16,000 Hz`, `16-bit signed PCM mono`, `30 ms` buffers = `480 samples = 960 bytes`). Zero Python `sounddevice`, zero PortAudio DLLs!
- **Live RMS Level Metering (`AudioLevel::level`)**: Port Freefall's `Audio.swift` formula (`db = 20 * log10(rms / 32768.0); level = ((db + 50.0) / 50.0).clamp(0.0, 1.0)`) and pipe it directly into `PhysicsEngine` at 60–120 Hz to animate **pulsing liquid-glass voice rings** around the Prompt Bar mic orb and active cursor!

#### B. Pure-Rust `EnergyVAD` + Noise Escape + `EarlyTranscriber` (`src/voice/vad.rs`, `src/voice/early.rs`)
Port Freefall's `vad.py` (141 lines), `early.py` (209 lines), and `utterance.py` (237 lines) directly into ~350 lines of zero-dependency Rust:
- **Adaptive Noise Floor**: `noise_db = 0.95 * noise_db + 0.05 * db`, `margin_db = 12.0`, `min_db = -45.0`, `start_ms = 90`, `hangover_ms = 500`, 10-chunk (`300 ms`) pre-roll ring buffer.
- **Noise Escape**: `noise_escape_ms = 750`, `noise_escape_db = 10.0`, `noise_steady_db = 6.0` — guarantees fan/AC hum never traps live hands-free mode.
- **Speculative `EarlyTranscriber`**: Starts local STT after `pause_ms = 250 ms` of trailing quiet *while the user is still holding `Ctrl+Space`* (or during VAD hangover). Uses strict continuation check (`after_margin_db = 6.0`, `after_min_db = -52.0 dBFS`) so any quiet trailing word invalidates the draft; otherwise, releasing `Ctrl+Space` yields the final transcript in **~0 ms**!
- **Silence Gate & Noise-Tag Scrubber (`utterance.rs`)**: Skip STT entirely if no 30 ms window exceeds `-55.0 dBFS` (`heard_speech`); strip `[BLANK_AUDIO]`, `(coughing)`, `[Silence]`, `♪` (`clean_transcript`).
- **Instant Multilingual Voice Kill Switch (`is_stop`)**: Intercept `"stop"`, `"cancel"`, `"abort"`, `"freeze"`, `"रुको"`, `"बंद करो"`, `"arrête"`, `"para"`, `"停止"` immediately after STT and call `state.emergency_stop("voice_stop")` without ever invoking Antigravity!

#### C. Zero-Cost, Zero-API-Key STT Backends (`src/voice/stt.rs`) — Tiered Strategy

To keep `Aether.exe` **tiny (`~3–4 MB`)** while delivering **instant, zero-cost, zero-API-key speech recognition** on Windows 11, implement a 3-tier pluggable `VoiceStt` trait (all free, zero API keys):

| Tier | Backend | Download Size | Latency (2s clip) | License / Cost | How It Works in Rust on Windows 11 |
| :--- | :--- | :--- | :--- | :--- | :--- |
| **Tier 1 (Default, Zero-Download, Built into Windows 11)** | **WinRT `Windows.Media.SpeechRecognition.SpeechRecognizer`** (fallback: Win32 SAPI 5.4 `ISpRecognizer`) | **0 MB** (preinstalled in Windows 11!) | **~150–350 ms** (streams live partial hypotheses while you talk!) | Built-in Windows OS / **\$0** | Add `Media_SpeechRecognition` feature to `windows` crate in `Cargo.toml`. Supports `ContinuousRecognitionSession` (`HypothesisGenerated` for live streaming caption in Prompt Bar + `ResultGenerated` for final text!) with zero external model downloads! |
| **Tier 2 (Optional Pro Local — Loopback `whisper.cpp`)** | **`whisper-server` on `127.0.0.1:8178`** (exact Freefall `whisper-local` protocol) | Optional user install (`ggml-base.bin`: `142 MB` or `ggml-small.bin`) | **~120–280 ms** (CPU/Vulkan/CUDA) | **MIT** (`ggml-org/whisper.cpp`) / **\$0** | Auto-detect `http://127.0.0.1:8178/v1/audio/transcriptions` (strict loopback-only check, no proxies, no redirects, no keys—copied straight from Freefall `stt.py`). |
| **Tier 3 (Optional Downloadable ONNX Assets from Freefall's Pinned Catalog)** | **NVIDIA `parakeet:v3` (int8 ONNX)** or **OpenAI `whisper:small` (quantized ONNX)** | `670 MB` (`parakeet:v3`) / `250 MB` (`whisper:small`), downloaded on demand to `%LOCALAPPDATA%\Aether\models\` | **~80–180 ms** (4 CPU threads via `ort` / `onnxruntime`) | `parakeet:v3`: **CC BY 4.0**; `whisper:small`: **MIT** / **\$0** | Reuse Freefall's **exact Hugging Face commits & SHA-256 hashes** from `src/freefall/audio/local_speech.py` (see Section 4.4.D below) with atomic `.part` download verification! |

> **Recommendation for v4.0 Launch**: Ship **Tier 1 (WinRT `SpeechRecognizer` live streaming + `EnergyVAD` mic metering)** AND **Tier 2 (auto-detected loopback `whisper.cpp` `/v1/audio/transcriptions`)** directly in `Aether.exe` v4.0! That adds **<120 KB** to `Aether.exe`, works **out-of-the-box on every Windows 11 PC with zero model downloads and zero paid API keys**, gives real-time streaming transcripts in the Prompt Bar while holding `Ctrl+Space`, and seamlessly upgrades to Whisper-grade multilingual accuracy if a user runs local `whisper-server` or downloads a Tier 3 model.

#### D. Verified Open Speech Model Catalog & Pinned SHA-256 Assets (from Freefall `local_speech.py`)

If v4.0 adds a 1-click "Download Offline Whisper/Parakeet" button in Voice Settings, reuse these verified revisions & SHA-256 checksums directly:

1. **`whisper:small` (MIT License — 250 MB, 99 languages including English & Hindi)**
   - Repo: `https://huggingface.co/onnx-community/whisper-small` @ commit `36050c46d777d46dc4b5f43f6d90574fc38f8732`
   - `onnx/encoder_model_quantized.onnx` (`92,326,160` bytes, SHA-256 `a43a83f3c5361cd591cfa7c36f14b43cf7cb22f47a415cc14a8d557be800fa92`)
   - `onnx/decoder_model_merged_quantized.onnx` (`156,750,845` bytes, SHA-256 `ec07c3cbb64172c39791e26ee870a65ac22b458c36722bfe2776b3dbf741e0c9`)
   - `vocab.json` (`1,036,584` bytes, SHA-256 `50d6a919f0a0601d56a04eb583c780d18553aa388254ba3158eb6a00f13e2c1a`)
2. **`parakeet:v3` (CC BY 4.0 — 670 MB, ultra-fast 25 European languages, 4 CPU threads optimal)**
   - Repo: `https://huggingface.co/istupakov/parakeet-tdt-0.6b-v3-onnx` @ commit `676e7dfc730a954fba4463b3c03611ab513fa273`
   - `encoder-model.int8.onnx` (`652,183,999` bytes, SHA-256 `6139d2fa7e1b086097b277c7149725edbab89cc7c7ae64b23c741be4055aff09`)
   - `decoder_joint-model.int8.onnx` (`18,202,004` bytes, SHA-256 `eea7483ee3d1a30375daedc8ed83e3960c91b098812127a0d99d1c8977667a70`)
3. **`whisper.cpp` `ggml-base.bin` (MIT License — 142 MB, loopback server)**
   - URL: `https://huggingface.co/ggerganov/whisper.cpp/resolve/5359861c739e955e79d9a303bcbc70fb988958b1/ggml-base.bin`
   - SHA-256: `60ed5bc3dd14eea856493d334349b405782ddcaf0028d4b5df4088345fba2efe`

---

## 5. Summary: Top 6 Upgrades to Build Into Aether v4.0 Right Now

1. **Zero-Model Instant Command Engine (`src/instant.rs`)**: Execute scrolling, browser shortcuts, tab/zoom controls, `open <app/url>`, and unique named UIA button clicks locally in **<10 ms with 0 LLM tokens** (adapted from `freefall/instant.py`).
2. **Persistent `Windows.Graphics.Capture` + Native WIC JPEG + `ChangeGate` Settling**: Keep a 3-buffer free-threaded capture stream alive and encode via `IWICImagingFactory` (`~3–12 ms` vs v3.0's `150–250 ms` per-call DXGI init), paired with `4x4`-cell caret-ignoring `ActOrWait` settling (`clients/windows/src/win/{capture,jpeg}.rs`, `settle.py`).
3. **Single-Roundtrip Cached UIA + Zero-Mouse-Steal Actuation**: Upgrade `src/platform/uia.rs` to `ElementFromHandleBuildCache` + `CUIAutomation8` `2s` timeouts and add direct UIA `InvokePattern`/`ValuePattern`/`TogglePattern` + `PostMessageW` actuation so **`Skydive`** clicks never miss and **`Team`** mode drives 2+ windows simultaneously without mouse/focus collisions (`clients/windows/src/win/{ax,input}.rs`).
4. **Windows-Native Zero-Cost Live Voice (`Ctrl+Space` PTT + Live Streaming)**: Combine WinRT `SpeechRecognizer` (0 MB download, live partial captions) + auto-detected loopback `whisper.cpp` + Freefall's pure-Rust `EnergyVAD` (with Noise Escape), speculative `EarlyTranscriber`, multilingual `is_stop()`, and live mic-RMS glass rings (`audio/{vad,early,utterance}.py`, `Audio.swift`).
5. **Skydive Micro-Latency Choreography & Visual States**: Add `OperatingMode::{Skydive, Burst, Team}` with overlapping `75 ms` upward-arc Bézier Skydive flights (`2–5 ms` settle/hold), `1.1 s` diagonal thinking shimmer, mic-reactive listening rings, and an inline clickable `Stop` pill alongside `Esc × 2` (`Flight.swift`, `BuddyViews.swift`).
6. **Defense-in-Depth Windows Safety & Privacy**: Port Freefall's MIT-licensed pre-JPEG **password manager blackout** (`1Password`, `Bitwarden`, `KeePassXC`, `CredentialUIBroker`), `IsPassword` fail-closed guard, user-modifier `GetAsyncKeyState` guard, Win11 Notepad safe typing, hook-loss fail-safe, and destructive-chord confirmation rules (`privacy.rs`, `rules.rs`, `keys.rs`, `monitor.rs`).
