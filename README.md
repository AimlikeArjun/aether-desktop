# Aether v5.0

**Pure native Rust desktop & multi-cursor engine for Windows 11, modeled on Skydive and powered by Antigravity.**

Single native `Aether.exe` binary (`~3 MB`). Zero external API keys. Translucent adaptive **Liquid Glass** UI with full stadium pills and `28px` rounded cards, smooth watchable **Skydive** cursor flight, two operating modes (**Skydive**, **Burst**), hands-free **Live Voice Call** (starts **OFF** — toggle from the Main Menu), **More** drawer with Cursor Speed & Quick Open, clean Task Manager shutdown without auto-respawn, and zero auto-start on PC boot.

---

## Quickstart

1. **Download [`Aether.exe`](https://github.com/AimlikeArjun/aether-desktop/releases/latest/download/Aether.exe)** from [GitHub Releases (`v5.0.0` / `latest`)](https://github.com/AimlikeArjun/aether-desktop/releases/latest) (or [`Aether-Windows-x64.zip`](https://github.com/AimlikeArjun/aether-desktop/releases/latest/download/Aether-Windows-x64.zip)) and launch it.
2. **Connect Antigravity** from the Main Menu (writes `Aether.exe --mcp` to Antigravity's `mcp_config.json` and installs the `aether-desktop` skill). Aether auto-opens the menu on first run if Antigravity isn't connected yet.
3. **Toggle Live Voice ON** in the Main Menu whenever you want hands-free spoken commands — or chat directly in Antigravity — and watch Aether glide cleanly across your desktop.

---

## What's New in v5.0

- **Translucent Adaptive Liquid Glass**: All four layered windows (dock, Main Menu, More drawer, Live Voice Call pill) sample the live wallpaper/window tint behind them every 250 ms and blend smoothly (`alpha` 98–142) with specular glass edges and zero rectangular DWM bleed.
- **Super-Curved Corners**: Full stadium pills (`r = 23px` dock, `r = 26px` Live Voice pill) and `28px` rounded cards rendered inside an `8px` transparent outer pad via `UpdateLayeredWindow`.
- **Smooth, Watchable Skydive Physics**: Tuned curved-arc glides with velocity tilt, spring settle, and click shockwaves so you can actually follow the cursor working (`Slow` | `Skydive` | `Fast` speeds in **More**).
- **2 Operating Modes**:
  - **Skydive** *(default)*: 1-cursor smooth, fast execution for linear browsing, UIA clicking, typing, and single-window workflows.
  - **Burst**: Parallel multi-cursor execution (`2..8` lanes) across independent controls, forms, and screen regions.
- **Hands-Free Live Voice Call (Starts OFF)**: Replaces the removed text Prompt Bar. Turn it on from the Main Menu to open the top-center Liquid Glass waveform pill for continuous multi-utterance commands, instant UIA/window/hotkey actions, mid-speech emergency stop (`stop`, `cancel`, `ruk jao`), mute/unmute, and one-click end call.
- **Fixed More Menu & Setup Tools**: Direct, reliable More drawer toggle containing **Cursor Speed**, **Quick Open** launchers (`YouTube`, `Chrome`, `GitHub`, `+ Add`), **Desktop Shortcut**, and **FL Studio Bridge**.
- **Clean Exit & Zero Auto-Start**: Never registers itself to run on Windows boot. Closing from the tray/Main Menu or ending the task in Task Manager exits cleanly, and `Aether.exe --mcp` will **not** respawn a closed daemon unless `auto_wake_daemon` is explicitly enabled in config.

---

## Architecture Highlights

- **Single Native Binary**: Pure Rust with Win32 DXGI/GDI capture, `CUIAutomation8`, `SendInput`, WinRT `SpeechRecognizer` / `waveIn`, layered `tiny-skia` Liquid Glass rendering, and zero blocking I/O on the UI thread.
- **Zero External API Keys**: Antigravity provides reasoning and cross-turn memory. Aether runs locally and exposes an MCP server over both Stdio and loopback Streamable HTTP.
- **Click-Through Overlay & Clean Win32 Lifecycle**: Right-edge dock and spring-physics cursors keep clicks passing straight through at rest (`WS_EX_LAYERED | WS_EX_TRANSPARENT`). Self-join-safe shutdown, named single-instance mutex (`Local\AetherDesktopGuiMutex_v5`), and detached exit watchdog prevent hung background exits.
- **Hardware-Speed Safety**:
  - **`Esc × 2`** (double-tap Escape): `<1ms` global low-level hook (`WH_KEYBOARD_LL`) that immediately halts active cursors, releases modifier keys, recalls cursors to the dock, and hides the overlay.
  - **Clean Exit**: Click **Quit** in the Main Menu or right-click the System Tray icon to exit Aether cleanly.

---

## MCP Integration

Aether implements MCP JSON-RPC 2.0 over two transports:

- **Stdio (default for Antigravity)**: `Aether.exe --mcp` (logs strictly to `stderr`; respects `auto_wake_daemon: false` so a closed daemon is never respawned unexpectedly).
- **Streamable HTTP**: `http://127.0.0.1:47821/mcp` (served directly by the running `Aether.exe` daemon).

### MCP Tools

| Tool | Purpose |
| :--- | :--- |
| `aether_observe` | Captures a live JPEG desktop screenshot (`0..999` normalized grid), visible windows, zero-token Windows UI Automation (`uia_elements`), drained voice prompts, and `SessionMemory`. |
| `aether_swarm_run` | Runs `1..8` simultaneous Liquid Glass cursor lanes (`skydive` 1-cursor default, `burst` parallel sweeps) at `smooth` (`Slow`), `fast` (`Skydive`), or `insane` (`Fast`) pace with batched actions and optional `observe_after`. |
| `aether_focus_or_open` | Focuses/restores an already open app or browser window (navigating URLs in-place) instead of spawning duplicate windows. |
| `aether_annotate` | Draws click-through Liquid Glass Coach callouts, boxes, rings, and arrows on screen without touching mouse input. |
| `aether_fl_beat` | Pure-Rust scale-locked MIDI/Piano Roll generator (`trap`, `drill`, `boombap`, `lofi`, `house`, `synthwave`) and live `device_AetherBridge` RPC. |
| `aether_stop` | Instant `<1ms` stop that cancels active lanes, recalls all cursors to the right-side dock, and hides the overlay. |

---

## Optional: FL Studio Bridge

Aether controls any Windows 11 app visually out of the box. For programmatic tempo, pattern, mixer, and Piano Roll scripting in FL Studio:

1. Create a virtual MIDI port named **`AetherBridge`** using [loopMIDI](https://www.tobias-erichsen.de/software/loopmidi.html).
2. Run `Aether.exe --install-fl-bridge` (or click **FL Studio Bridge** inside **More → Setup Tools**).
3. In **FL Studio → Options → MIDI Settings**, enable **`AetherBridge`** input and set the Controller type to **`AetherBridge`**.

---

## CLI Reference

```powershell
Aether.exe                         # Launch single-instance Liquid Glass Dock & HTTP MCP daemon
Aether.exe --mcp                   # Run Stdio JSON-RPC 2.0 MCP server for Antigravity
Aether.exe --connect-antigravity   # Register Aether MCP + aether-desktop skill in Antigravity
Aether.exe --install-fl-bridge     # Install embedded FL Studio MIDI & Piano Roll scripts
Aether.exe --version               # Print Aether version
```

---

## Building From Source

Requires Rust `1.80+` (`rustup`) on Windows 11 x64 (or cross-compile with `x86_64-pc-windows-gnu` + `mingw-w64`):

```powershell
cargo test
cargo build --release
# Output: target\release\Aether.exe
```

Releases: [v5.0.0](https://github.com/AimlikeArjun/aether-desktop/releases/tag/v5.0.0) · [Latest](https://github.com/AimlikeArjun/aether-desktop/releases/latest)

See [docs/V3_RUST_ARCHITECTURE.md](docs/V3_RUST_ARCHITECTURE.md) for the underlying native Rust architecture baseline.
