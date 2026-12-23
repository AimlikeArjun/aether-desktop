# Aether

**Liquid-translucent Windows 11 multi-cursor autonomous desktop AI.**

Download `Aether.exe`, double-click, paste a free Google AI Studio key, and tell Aether what to do on your desktop. Aether launches out of its right-side liquid-glass dock as a single cursor, bursts elastically to multiple parallel cursors when subtasks unlock, audits itself in real time, and returns to rest in milliseconds when done.

---

## Download & Run (No Python or Terminal Needed)

1. **Download [`Aether.exe`](https://github.com/AimlikeArjun/aether-desktop/releases/latest/download/Aether.exe)** from [**GitHub Releases**](https://github.com/AimlikeArjun/aether-desktop/releases/latest).  
   *(Want the fastest `<1.5s` launch? Download **`Aether-Windows-x64.zip`**, unzip, and run `Aether.exe`.)*
2. **Double-click `Aether.exe`** — the floating liquid-glass Chatbox and Right-Side Cursor Dock open immediately.
3. **Paste a free Google AI Studio API key** (`AQ.*` or `AIza*`) from [aistudio.google.com/apikey](https://aistudio.google.com/apikey) right into the inline key bar and click **Save**.
4. **Type any task** in the chatbox (e.g., *"Open Chrome and organize my bookmarks"*, *"Sort my Downloads folder by type"*, or *"Build a 140 BPM beat in FL Studio"*).

> **Tip:** Add `2–5` free keys from separate Google Cloud projects in **Settings → API Keys** to multiply free-tier rate limits with automatic `0 ms` failover.

---

## Why Aether

- **Native Windows 11 Liquid Glass + Full Click-Through**
  - Translucent obsidian glass Chatbox and `48px` right-edge Cursor Dock.
  - True `WS_EX_LAYERED | WS_EX_TRANSPARENT` click-through and scroll-wheel pass-through overlay that automatically hides itself the instant cursors dock, pause, or stop—never blocking your mouse or scroll wheel.
  - `WDA_EXCLUDEFROMCAPTURE` hides Aether's own cursors and chrome from vision screenshots.
- **Skydive-Fast Elastic `1 → N → 1` Multi-Cursor Engine**
  - Batched compound actions, sub-second DXGI/`mss` capture + zero-token Windows UI Automation (`CUIAutomation8`), and crisp 60fps spring physics (`0.15s` launch, `0.16s` dock return).
  - Scales cleanly from 1 solo cursor up to 8 parallel cursors only when independent subtasks unlock, then docks idle cursors automatically.
- **Instant Human Control & Safety**
  - **`Esc ×2`** (double-tap within 450 ms): Hardware emergency stop (`<10 ms`), releases all modifier keys, hides overlay immediately, and returns 100% mouse/keyboard control.
  - **Move physical mouse or click**: Instant automatic pause so you never fight the cursor.
  - **Destructive-action confirmation**: Pauses before permanent delete, overwrite, payment, or send actions.
  - **Normal Quit (`×`)**: Cleanly exits from the Chatbox title bar, right-click Dock menu, or System Tray.
- **Free-Tier Gemini Key Pool (`$0`)**
  - Seamlessly supports both new Google AI Studio **`AQ.*`** keys (automatic Developer API / Vertex Express detection) and classic **`AIza*`** keys, with instant 429 rotation and automatic 404 model waterfall skip.
- **Pluggable Expert Packs**
  - General-purpose Windows 11 automation by default. Specialized domain packs (such as **FL Studio** or your own custom app packs created in **Settings → Experts**) activate automatically only when relevant to your prompt or foreground app.

---

## Keyboard Shortcuts

| Shortcut / Action | Behavior |
|---|---|
| **`Ctrl+Space`** or **`Alt+Space`** | Show / Hide the floating Liquid Chatbox |
| **`Esc ×2`** | **Emergency Stop** — immediate full mouse/scroll/keyboard control |
| **Move physical mouse or click** | **Instant Takeover** — pauses active cursors immediately |
| **`×`** (Chatbox) / Right-click Dock / System Tray | Cleanly quit Aether |

---

## Optional: FL Studio Expert Pack (0-Token Bridge)

Aether works across any Windows app visually out of the box. If you produce music in **FL Studio**, you can optionally enable Aether's programmatic MIDI / Piano Roll bridge and loopback audio auditor:

1. Create a virtual MIDI port named **`AetherBridge`** using [loopMIDI](https://www.tobias-erichsen.de/software/loopmidi.html).
2. In Aether, open **Settings → Experts → Install FL Studio Bridge** (or run `aether --install-fl-bridge`).
3. In **FL Studio → Options → MIDI Settings**, enable **`AetherBridge`** input and set Controller type to **`AetherBridge`**.

---

## Developer Setup & Building `Aether.exe` Locally

**Requirements:** Windows 11 and Python **3.11+**.

```bat
:: 1. Create .venv and install runtime dependencies
setup.bat

:: 2. Run from source (windowless GUI)
run.bat

:: 3. Build standalone dist\Aether.exe locally
build_exe.bat

:: Or build the fast-startup folder distribution (dist\Aether\Aether.exe)
build_exe.bat --onedir
```

### CLI Flags (Advanced / Debugging)

```bat
python -m aether                                 :: Launch native GUI
python -m aether --prompt "Organize Desktop"     :: Launch GUI and start a task immediately
python -m aether --headless --prompt "..."       :: Run orchestrator in terminal without GUI
python -m aether --install-fl-bridge             :: Install FL Studio MIDI & Piano Roll scripts
python -m aether --version                       :: Print version
```

---

## Documentation & Architecture

- [**System Architecture & Module Contracts**](docs/ARCHITECTURE.md)
- [**AI Models, Multi-Cursor Swarm & Expert Research**](docs/RESEARCH_AI_AND_AGENTS.md)
- [**Windows 11 Liquid Glass & Native Automation Research**](docs/RESEARCH_WIN11_UI.md)
