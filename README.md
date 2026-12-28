# Aether v4.0

**Pure native Rust desktop & multi-cursor engine for Windows 11, powered by Antigravity.**

Single native `Aether.exe` binary (`~3 MB`). Zero external API keys. Three operating modes (**Skydive**, **Burst**, **Team**), movable Liquid Glass **Prompt Bar**, **Quick Drawer** task launchers, **Live Voice Control**, 120fps vector cursors, and full click/scroll pass-through at rest.

---

## Quickstart

1. **Download [`Aether.exe`](https://github.com/AimlikeArjun/aether-desktop/releases/latest/download/Aether.exe)** from [GitHub Releases (`v4.0.0` / `latest`)](https://github.com/AimlikeArjun/aether-desktop/releases/latest) (or [`Aether-Windows-x64.zip`](https://github.com/AimlikeArjun/aether-desktop/releases/latest/download/Aether-Windows-x64.zip)) and launch it.
2. **Connect Antigravity** from the dock (registers `Aether.exe --mcp` in Antigravity's `mcp_config.json` and installs the `aether-desktop` skill).
3. **Type, tap a Quick Drawer task, or speak a command** via the Prompt Bar — or chat directly in Antigravity — and watch Aether drive your desktop.

---

## What's New in v4.0

- **3 Operating Modes**:
  - **Skydive** *(default)*: 1-cursor ultra-fast execution for linear browsing, typing, navigation, and batched single-window flows.
  - **Burst**: Rapid parallel multi-cursor execution (`2..8` lanes) across independent controls, forms, and screen regions.
  - **Team**: `2+` coordinated independent cursors assigned distinct sub-tasks and roles across apps and panels.
- **Movable Prompt Bar**: Drag the Liquid Glass bar anywhere on screen and dispatch tasks without switching windows.
- **Quick Drawer Tasks**: One-click shortcuts for **YouTube**, **Chrome**, **GitHub**, and **custom tasks**.
- **Live Voice Control**: Hands-free voice command input alongside typed prompts and Antigravity chat.

---

## Architecture Highlights

- **Single Native Binary**: Pure Rust with Win32 DXGI/GDI capture, `CUIAutomation8`, `SendInput`, layered Liquid Glass rendering, and `tiny-skia` vector cursors. Zero Python, Electron, or runtime installers.
- **Zero External API Keys**: Antigravity provides reasoning and cross-turn memory. Aether runs locally and exposes an MCP server over both Stdio and loopback Streamable HTTP.
- **120fps Click-Through Overlay**: Right-edge translucent dock and spring-physics cursors with tapered motion trails that auto-hide when idle (`WS_EX_LAYERED | WS_EX_TRANSPARENT`) so mouse clicks and scrolling pass straight through.
- **Hardware-Speed Safety & Clean Exit**:
  - **`Esc × 2`** (double-tap Escape): `<1ms` global low-level hook (`WH_KEYBOARD_LL`) that immediately halts active cursors, releases modifier keys, recalls cursors to the dock, and hides the overlay.
  - **Clean Exit**: Right-click the System Tray icon to exit Aether cleanly.

---

## MCP Integration

Aether implements MCP JSON-RPC 2.0 over two transports:

- **Stdio (default for Antigravity)**: `Aether.exe --mcp` (automatically wakes the GUI daemon if not already running; logs strictly to `stderr`).
- **Streamable HTTP**: `http://127.0.0.1:47821/mcp` (served directly by the running `Aether.exe` daemon).

### MCP Tools

| Tool | Purpose |
| :--- | :--- |
| `aether_observe` | Captures a live JPEG desktop screenshot (`0..999` normalized grid), visible windows, zero-token Windows UI Automation (`uia_elements`), and `SessionMemory`. |
| `aether_swarm_run` | Runs `1..8` simultaneous Liquid Glass cursor lanes (`skydive` 1-cursor default, `burst` parallel sweeps, `team` 2+ coordinated lanes) at `smooth`, `fast`, or `insane` pace with batched actions and optional `observe_after`. |
| `aether_focus_or_open` | Focuses/restores an already open app or browser window (navigating URLs in-place) instead of spawning duplicate windows. |
| `aether_annotate` | Draws click-through Liquid Glass Coach callouts, boxes, rings, and arrows on screen without touching mouse input. |
| `aether_fl_beat` | Pure-Rust scale-locked MIDI/Piano Roll generator (`trap`, `drill`, `boombap`, `lofi`, `house`, `synthwave`) and live `device_AetherBridge` RPC. |
| `aether_stop` | Instant `<1ms` stop that cancels active lanes, recalls all cursors to the right-side dock, and hides the overlay. |

---

## Optional: FL Studio Bridge

Aether controls any Windows 11 app visually out of the box. For programmatic tempo, pattern, mixer, and Piano Roll scripting in FL Studio:

1. Create a virtual MIDI port named **`AetherBridge`** using [loopMIDI](https://www.tobias-erichsen.de/software/loopmidi.html).
2. Run `Aether.exe --install-fl-bridge` (or trigger **Install FL Bridge** from the dock).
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

Requires Rust `1.80+` (`rustup`) on Windows 11 x64:

```powershell
cargo test
cargo build --release
# Output: target\release\Aether.exe
```

Releases: [v4.0.0](https://github.com/AimlikeArjun/aether-desktop/releases/tag/v4.0.0) · [Latest](https://github.com/AimlikeArjun/aether-desktop/releases/latest)

See [docs/V3_RUST_ARCHITECTURE.md](docs/V3_RUST_ARCHITECTURE.md) for the underlying native Rust architecture baseline.
