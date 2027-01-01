# Aether v6.0 — Skydive Live Stream Engine for Windows 11

**Pure native Rust real-time computer-use agent for Windows 11, rebuilt around Skydive's continuous live video + live voice streaming architecture.**

Single native `Aether.exe` binary. Replaces slow screenshot-by-screenshot turn-based loops with a **continuous desktop video feed + live 16 kHz voice audio stream**, allowing the model to watch live UI changes simultaneously and start acting while you are still speaking.

---

## How Aether v6.0 Works (Skydive Concept for Windows)

| Layer | How It Works on Windows 11 |
| :--- | :--- |
| **Live Video Feed (No Static Screenshot Pauses)** | Persistent DXGI/WGC desktop capture + Win32 WIC JPEG encoding with pre-encode password-manager blackout and change-gated adaptive streaming (`src/live/session.rs`, `src/platform/capture.rs`). |
| **Live Voice Token Stream & Barge-In** | Native Win32 `waveInOpen` streams `16 kHz` PCM16 audio tokens continuously; `waveOutOpen` plays `24 kHz` voice replies with instant barge-in flush (`src/voice/mic.rs`, `src/voice/speaker.rs`). Mid-task voice instructions redirect the agent immediately. |
| **Free-Tier Live Model Backend** | Connects directly via pure-Rust TLS WebSocket to **Google Gemini Live 1** (`models/gemini-live-1`, **Free Tier** via Google AI Studio), with optional **OpenAI Realtime** and zero-key **Antigravity MCP** fallback (`src/live/gemini.rs`, `src/live/openai.rs`). |
| **Lean Local Windows Action Executor** | Executes the short Skydive action set (`move_pointer`, `click`, `drag`, `type_text`, `press_key`, `scroll`, `open_app`, `done`) on a `0..999` normalized grid via native Win32 `SendInput` + 120fps Liquid Glass cursor flight (`src/live/executor.rs`). |
| **Real-Time Control & Safety Gate** | Moving your physical mouse immediately takes priority (`KillSwitch` user yield). Sensitive actions (sending emails, deleting files, `Alt+F4`, `Shift+Delete`, destructive terminal commands, payments) pause for explicit review (`src/safety.rs`). Double-tap **`Esc × 2`** halts everything in `<1ms`. |

---

## Quickstart (100% Free with Gemini Live 1)

1. **Get a free Gemini API key** from [Google AI Studio](https://aistudio.google.com/apikey) and set it as an environment variable:
   ```powershell
   setx GEMINI_API_KEY "your-free-key-here"
   ```
   *(Or add `"gemini_api_key": "..."` in `%APPDATA%\Aether\config.json`.)*
2. **Download & run [`Aether.exe`](https://github.com/AimlikeArjun/aether-desktop/releases/latest/download/Aether.exe)** (or launch directly with `Aether.exe --live`).
3. Click **Start Live Stream** in the translucent Liquid Glass menu and talk naturally — Aether watches your desktop continuously and acts in real time.

### Switching Backends
Use **More → Switch Live Engine** (or `live_provider` in `config.json`) to switch between:
- **`gemini_live`** *(default, Free Tier)* — Google Gemini Live 1 (`models/gemini-live-1`)
- **`openai_realtime`** — OpenAI Realtime API (`OPENAI_API_KEY`)
- **`antigravity_mcp`** — Zero-key Antigravity MCP fallback (`Aether.exe --mcp`)

---

## CLI Reference

```powershell
Aether.exe                         # Launch Liquid Glass Dock & Live Daemon (single-instance)
Aether.exe --live                  # Launch Daemon and immediately start Skydive Live Stream
Aether.exe --mcp                   # Run Stdio JSON-RPC 2.0 MCP Server fallback for Antigravity
Aether.exe --connect-antigravity   # Register Aether MCP + SKILL.md in Antigravity
Aether.exe --version               # Print Aether 6.0.0
```

---

## Building From Source

Requires Rust `1.80+` on Windows 11 x64:

```powershell
cargo test
cargo build --release
# Output: target\release\Aether.exe
```
