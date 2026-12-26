# Aether v3.0

**Pure native Rust multi-cursor desktop engine for Windows 11, powered by Antigravity.**

Single ~5 MB `Aether.exe` binary. Zero API keys. Full Antigravity cross-turn memory. 120fps Liquid Glass right-side dock, Higgsfield-speed parallel cursors (`1..8`), and 100% click/scroll pass-through.

---

## Quickstart

1. **Download [`Aether.exe`](https://github.com/AimlikeArjun/aether-desktop/releases/latest/download/Aether.exe)** from [GitHub Releases](https://github.com/AimlikeArjun/aether-desktop/releases/latest) (or [`Aether-Windows-x64.zip`](https://github.com/AimlikeArjun/aether-desktop/releases/latest/download/Aether-Windows-x64.zip)) and double-click it.
2. **Click the right-side Liquid Glass Dock**, then click **Connect Antigravity** (registers `Aether.exe --mcp` in Antigravity's `mcp_config.json` and installs the `aether-desktop` skill).
3. **Chat in Antigravity** and watch Aether's cursors operate on your desktop.

---

## Architecture Highlights

- **Single Native Binary (`~5 MB`)**: Pure Rust with Win32 DXGI/GDI capture, `CUIAutomation8`, `SendInput`, DirectComposition/Layered Liquid Glass rendering, and `tiny-skia` vector cursors. Zero Python, Electron, or runtime installers.
- **Zero External API Keys**: Antigravity is the brain and persistent session memory. Aether runs locally and exposes an MCP server over both Stdio and loopback Streamable HTTP.
- **120fps Liquid Glass Dock & Click-Through Overlay**: Right-edge translucent dock that fans out `1..8` parallel cursors with spring physics and tapered motion trails, then auto-hides the overlay at rest (`WS_EX_LAYERED | WS_EX_TRANSPARENT`) so your mouse and scroll wheel pass straight through.
- **Hardware-Speed Safety & Clean Exit**:
  - **`Esc × 2`** (double-tap Escape): `<1ms` global low-level hook (`WH_KEYBOARD_LL`) that immediately halts all cursors, releases modifier keys, snaps cursors back to the dock, and hides the overlay.
  - **Normal Quit**: Click the dock popover or right-click the System Tray icon and choose **Quit Aether**.

---

## MCP Integration

Aether implements MCP JSON-RPC 2.0 over two transports:

- **Stdio (default for Antigravity)**: `Aether.exe --mcp` (automatically wakes the GUI dock daemon if not already running; logs strictly to `stderr`).
- **Streamable HTTP**: `http://127.0.0.1:47821/mcp` (served directly by the running `Aether.exe` daemon).

### MCP Tools

| Tool | Purpose |
| :--- | :--- |
| `aether_observe` | Captures a live JPEG desktop screenshot (`0..999` normalized grid), visible windows, zero-token Windows UI Automation (`uia_elements`), and `SessionMemory`. |
| `aether_swarm_run` | Runs `1..8` simultaneous Liquid Glass cursor lanes at `smooth`, `fast`, or `insane` pace with batched clicks, drags, typing, hotkeys, scrolls, and optional `observe_after`. |
| `aether_focus_or_open` | Focuses/restores an already open app or browser window (navigating URLs in-place) instead of spawning duplicate windows. |
| `aether_annotate` | Draws click-through Liquid Glass Coach callouts, boxes, rings, and arrows on screen without touching mouse input. |
| `aether_fl_beat` | Pure-Rust scale-locked MIDI/Piano Roll generator (`trap`, `drill`, `boombap`, `lofi`, `house`, `synthwave`) and live `device_AetherBridge` RPC. |
| `aether_stop` | Instant `<1ms` stop that cancels active lanes, recalls all cursors to the right-side dock, and hides the overlay. |

---

## Optional: FL Studio Bridge

Aether controls any Windows 11 app visually out of the box. For programmatic tempo, pattern, mixer, and Piano Roll scripting in FL Studio:

1. Create a virtual MIDI port named **`AetherBridge`** using [loopMIDI](https://www.tobias-erichsen.de/software/loopmidi.html).
2. Click **Install FL Bridge** in the Aether dock popover (or run `Aether.exe --install-fl-bridge`).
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

See [docs/V3_RUST_ARCHITECTURE.md](docs/V3_RUST_ARCHITECTURE.md) for full architecture details.
