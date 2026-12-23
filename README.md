# Aether

**Liquid-translucent Windows 11 multi-cursor autonomous desktop AI.**  
One minimal obsidian glass dock pinned to the right edge of your screen. Ask Aether anything—it reasons directly from your desktop, launches smoothly out of the dock as 1 cursor, bursts elastically to `N` synchronized colored cursors when parallel work unlocks, audits itself continuously, and glides back to rest when done.

Built for **$0** on Google AI Studio's free tier, with pluggable **Expert Packs** (starting with **General Windows 11** and an end-to-end **FL Studio Beatmaking Bridge**).

---

## Key Features

- **Liquid Translucent Windows 11 Glass + Right-Side Resting Dock**
  - Native Windows 11 DWM Desktop Acrylic & Mica (`DWMWA_SYSTEMBACKDROP_TYPE`), Per-Monitor DPI v2 sharpness, and `WDA_EXCLUDEFROMCAPTURE` so Gemini never sees Aether's own cursors or chrome in screenshots.
  - Ultra-minimal `54px` vertical dock on the right edge where cursors gently rest while idle, launch along smooth cubic Bézier arcs, track with critically damped spring physics at 60fps (`0%` idle CPU), emit click ripples, and shimmer softly on return.
- **Elastic `1 → N → 1` Multi-Cursor Scaling**
  - Starts with **1 solo Navigator cursor** for sequential actions (e.g., opening Start, launching an app).
  - Bursts dynamically to **`2–5` specialized cursors** (up to 8) only when genuinely parallel subtasks unlock on the live task DAG, then returns idle cursors to the right dock automatically.
- **Autonomous Home-Screen Reasoning & Live Steering**
  - No brittle hardcoded app scripts required—Aether perceives your live screen via fast DXGI/`mss` capture + zero-token Windows UI Automation (`CUIAutomation8`), plans a dynamic task graph, and lets you type live mid-run steering in the bottom-center Command Bar without resetting completed work.
  - Decoupled **Model Effort** (`Fast` / `Bal` / `Deep`) and **Action Pace** (`Calm` / `Smooth` / `Turbo`) controls.
- **Free-Tier Multi-Project Gemini Key Pool (`$0`)**
  - Pool `1–5` free Google AI Studio API keys from **separate GCP projects** to multiply free RPM/RPD quotas with instant `0 ms` HTTP 429 failover and cross-model waterfalls (`gemini-3.5-flash-lite` workers, `gemini-helium` / `gemini-4-hydrogen` planner, `gemini-decision-2` auditor).
  - Raw API keys are stored locally only, masked in all UI/logs, and never committed.
- **Continuous 3-Layer Auditor & Hardware Safety Guard**
  - **Layer 0:** 0-token destructive-action gate (pauses with a translucent `SafetyModal` for Approve/Deny before delete, overwrite, payment, or send actions).
  - **Layer 1:** `<5 ms` 0-token frame-diff stall detection + WASAPI loopback audio DSP metrics (silence, peak dBFS, clipping, low-end mud).
  - **Layer 2/3:** Multimodal `gemini-decision-2` rubric audit + live `GraphPatch` recovery on stalls or unexpected modals.
  - Dedicated Win32 `WH_KEYBOARD_LL` / `WH_MOUSE_LL` hooks filter Aether's own synthetic input (`LLMHF_INJECTED` / `AETHER_EXTRA_INFO`) so moving your physical mouse yields control immediately and double-tapping `Esc` kills everything in `<10 ms`.
- **Pluggable Expert Packs + FL Studio Beatmaking Bridge**
  - Soft-matched domain playbooks (`knowledge.md`, `shortcuts.json`, `auditor_rubric.md`, and optional 0-token programmatic tools). Create your own Expert Pack for any app directly inside **Settings → Expert Packs**.

---

## 1-Click Windows 11 Quickstart

**Requirements:** Windows 11 (22H2+ recommended; 21H2 supported) and Python **3.11+**.

1. **Install** — Double-click **`setup.bat`** (or run it in Terminal).  
   It verifies Python 3.11+, creates `.venv`, and installs all dependencies cleanly.
2. **Preview the Multi-Cursor Choreography (Zero API Keys Needed)**  
   ```bat
   run.bat --demo
   ```
   Watch Aether launch 1 solo Navigator cursor from the right-side dock, burst elastically to 5 synchronized colored cursors + Auditor, and glide smoothly back into the dock.
3. **Launch Aether** — Double-click **`run.bat`**.
4. **Add Free Gemini Keys**  
   Press **`Ctrl+Space`** (or click the right dock) → **Settings (sliders icon)** → **Gemini Keys (Free Tier)** → paste `1–5` free keys from [Google AI Studio](https://aistudio.google.com/apikey) created under **separate GCP projects**, click **Test Key**, and hit **Save Changes**.
   *(Alternatively, copy `.env.example` to `.env` and set `GEMINI_API_KEYS=key1,key2,...`.)*

---

## Keyboard Shortcuts & Safety

| Shortcut / Action | Behavior |
|---|---|
| **`Ctrl+Space`** or **`Alt+Space`** | Toggle the bottom-center Liquid Command Bar (submit a goal when idle, or steer live mid-run) |
| **`Esc ×2`** (double-tap within 450 ms) | **Hardware Emergency Stop** (`<10 ms` kill switch, releases all modifiers, crimson glass flash, docks all cursors) |
| **Move physical mouse (`>12px`) or click** | **Instant Human Takeover** — pauses active cursors immediately so you never fight the mouse |
| **Destructive Action Modal** | Pauses before delete/overwrite/send/terminal actions with **Approve** / **Deny** (`Esc`) |
| **Click Right Dock / System Tray** | Toggle Command Bar, preview Demo, Pause/Resume, Stop, or open Settings |

---

## CLI Options

```bat
run.bat                                   :: Launch liquid-glass GUI & right-side dock
run.bat --demo                            :: Launch GUI and auto-play 1 -> 5 -> 1 choreography demo
run.bat --prompt "Organize my Desktop"    :: Launch GUI and start a goal immediately
run.bat --headless --demo                 :: Run orchestrator in terminal without Qt GUI
run.bat --install-fl-bridge               :: 1-click install FL Studio MIDI & Piano Roll scripts
run.bat --version                         :: Print Aether version
```

---

## FL Studio Beatmaking Setup Guide

Aether can control FL Studio visually out of the box, and unlocks **0-token programmatic beatmaking** (scale-locked MIDI/Piano Roll note injection, mixer/transport RPC, and WASAPI loopback audio-aware auditing) with a 2-minute one-time setup:

1. **Install optional audio/MIDI extras** (in the Aether repo folder):
   ```bat
   .venv\Scripts\pip.exe install -e ".[fl]"
   ```
2. **Create a free virtual MIDI loopback port:**  
   Install [loopMIDI](https://www.tobias-erichsen.de/software/loopmidi.html), launch it, and add a port named **`AetherBridge`**.
3. **1-Click Install Aether's FL Studio Scripts:**  
   Either click **Settings → Expert Packs → Install FL Studio Bridge** inside Aether, or run:
   ```bat
   run.bat --install-fl-bridge
   ```
   This installs:
   - `Documents\Image-Line\FL Studio\Settings\Hardware\AetherBridge\device_AetherBridge.py`
   - `Documents\Image-Line\FL Studio\Settings\Piano roll scripts\Aether\aether_apply.pyscript`
4. **Enable in FL Studio:**  
   Open **FL Studio → Options → MIDI Settings** → select **`AetherBridge`** under Input → toggle **Enable** → set **Controller type** to **`AetherBridge`**.
5. **Make a beat:**  
   Press **`Ctrl+Space`** and type:  
   `Make a dark 140 BPM F-minor trap beat in FL Studio with punchy 808 glides and crisp hi-hat rolls`

---

## Documentation & Architecture

- [**System Architecture & Module Contracts**](docs/ARCHITECTURE.md) — Threading topology, `SwarmEvent` contracts, and module boundaries.
- [**AI Models, Multi-Cursor Swarm & FL Studio Research**](docs/RESEARCH_AI_AND_AGENTS.md) — Late-2026 free-tier Gemini waterfalls, elastic `1 → N → 1` Blackboard, 3-layer Auditor, and DAW bridge design.
- [**Windows 11 Liquid Glass & Native Automation Research**](docs/RESEARCH_WIN11_UI.md) — DWM Acrylic/Mica composition rules, `WDA_EXCLUDEFROMCAPTURE`, 40-byte x64 `SendInput`, and `WH_KEYBOARD_LL` / `WH_MOUSE_LL` safety hooks.
