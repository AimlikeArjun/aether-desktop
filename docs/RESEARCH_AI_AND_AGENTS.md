# Aether — AI, Computer-Use & Multi-Agent Research Specification

> **Status:** Verified Research & Engineering Blueprint (Late December 2026)  
> **Target Product:** **Aether** — Free, super-fast, minimal Windows 11 multi-cursor autonomous desktop AI (inspired by OpenAI Skydive, powered by Google AI Studio Free-Tier Gemini API keys).  
> **Scope:** Competitive UX/architecture teardown, Gemini API late-2026 free-tier model & quota strategy, elastic `1 → N → 1` multi-agent blackboard architecture, FL Studio Expert Pack integration, and free open-source Windows 11 control libraries.

---

## 1. Competitive Landscape: OpenAI Skydive & Open-Source Rivals

### 1.1 OpenAI Skydive Teardown (Dec 14, 2026 macOS / Dec 18, 2026 Windows)

OpenAI Skydive (powered by `GPT-6.1 Terra`, bundled in ChatGPT Pro `$100–$500/mo` and Business Premium) shifted desktop automation from slow asynchronous "click-and-wait" bots to a **real-time collaborative desktop peer**. Aether should adopt every core UX invariant while remaining **$0, open-architecture, Windows-11-native, and multi-cursor capable**:

| Skydive Concept | How Skydive Implements It | Aether Design Requirement |
| :--- | :--- | :--- |
| **Real-Time Screen Awareness** | Streams live desktop video continuously instead of request-screenshot → act → request-screenshot loops (17×–26× faster reaction; ~2 min vs ~11 min on OSWorld 2.1). | Run a local **DXGI continuous frame ring buffer** (`dxcam`, 15–30 FPS local diffing at 0 tokens) + stream frames to Gemini on visual deltas or via optional `gemini-live-duplex-1` (1 FPS live video + full-duplex audio). |
| **Decoupled Model Speed vs. Action Speed** | **Model Speed** (`Default` vs `Fastest`) controls inference/thinking budget. **Action Speed** (`Deliberate`, `Balanced`, `Fast`) independently controls cursor glide, click cadence, and typing speed. | Expose two independent sliders in Aether's minimal HUD: **AI Effort** (`minimal` / `low` / `medium` / `high` `thinking_level`) and **Cursor Pace** (`Watchable` / `Brisk` / `Instant`), so fast models can still move slowly enough for humans to audit visually. |
| **On-Screen Annotations ("Teach + Do")** | Draws click-through overlay circles, arrows, pointers, and customizable-color text callouts on top of apps to guide the user or narrate steps faster than voice. | Build a hardware-accelerated transparent click-through Windows 11 overlay (`WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST`) supporting **Coach Mode** (circle/highlight without clicking) and **Do Mode** (multi-cursor badges + live intent pill). |
| **2-Tier Safety & HITL Review Pauses** | Fast first-tier safety probe escalates to a low-latency reasoning monitor; pauses for a countdown & asks review before irreversible actions (sending messages, deleting files, purchases). | Pre-action **Layer 2 Safety Gate** (`gemini-decision-2`, ~123 ms) evaluating 7 risk categories; irreversible actions trigger a compact on-screen **Review Pill** with explicit `[Approve]` / `[Cancel]` (and configurable auto-pause rules). |
| **Physical Mouse & Keyboard Override** | Hardware user input always supersedes agent input; moving the mouse or typing immediately yields control. | Install Win32 low-level hooks (`WH_MOUSE_LL`, `WH_KEYBOARD_LL`) checking `LLMHF_INJECTED == 0` / `LLKHF_INJECTED == 0`. Any physical mouse movement >12 px or keypress **immediately pauses all cursors in <5 ms** and enters `USER_TAKEOVER` state. |
| **Double-Esc Kill Switch** | Pressing `Esc` twice within 1 second (or toggle hotkey / Stop button) halts the entire session immediately. | Hardware-hooked **Double-Esc (<400 ms window)** aborts all active cursors, releases any held mouse/modifier keys (`mouse_up`, `key_up`), and cancels in-flight API calls in **<10 ms** (matching DeskDive's <11 ms benchmark). |
| **Live Mid-Task Steering** | Switch seamlessly between voice and text in one session; agent starts acting while the user is still speaking and adapts mid-flight. | Non-blocking **Steering Bar + Push-to-Talk/VAD** that injects `USER_STEER` events directly onto the Live Blackboard, triggering incremental DAG mutation without resetting completed work. |
| **Quota & Privacy Transparency** | Never persists raw screen video/audio; displays quota warnings (10–40%) and pauses at 50%. | Local-first privacy: auto-mask password fields & blocklisted window titles before API egress; show live per-project free-tier RPM/RPD meter in the minimal HUD. |

### 1.2 Open-Source Rivals & GUI Grounding Research (2025–Late 2026)

| Project / Paper | Core Architecture | Concrete Takeaway for Aether |
| :--- | :--- | :--- |
| **DeskDive** (`github.com/lymvista/DeskDive`, Dec 2026, MIT/Apache-2.0) | ~16 MB native Rust binary (Win/Mac/Linux); <6 ms capture, <11 ms double-Esc kill switch, mouse-move pause, model-agnostic via MCP (Gemini, DeepSeek, Ollama). | Validates lightweight native capture + hardware safety loop + MCP tool surface. Aether adopts its <10 ms kill-switch invariant and low-overhead capture architecture. |
| **FreeFall** (`github.com/walidboulanouar/freefall`, Dec 2026) | Open-source Python voice+screen Skydive clone (36k+ stars, macOS-first), model-agnostic. | Proves Python orchestration + streaming voice/screen loop is viable for rapid iteration when capture/hooks stay native. |
| **UI-TARS / UI-TARS-1.5 / UI-TARS-2** (`bytedance/UI-TARS-desktop`) | Native end-to-end VLM combining perception, spatial grounding, reflection, and unified action space. | Shows the value of **trajectory memory + reflection** (keeping compact action-intent history rather than dumping 20 raw screenshots into context). |
| **Microsoft OmniParser v2** (`v2.0.1`, `microsoft/OmniParser`) | `icon_detect` (fine-tuned YOLOv8) + `icon_caption` (Florence-2-base) → **Set-of-Mark (SoM)** numbered bounding boxes (~0.6–0.8 s/frame on GPU; lifted GPT-4o ScreenSpot-Pro from 0.8% → 39.6%). | **Don't run heavy GPU Florence-2 by default** (Aether must stay lightweight/CPU-friendly on any Windows 11 PC), **DO adopt Set-of-Mark overlays** generated in <40 ms from Windows UIA + RapidOCR + OpenCV icon boxes when grounding dense UIs. *(Security note: if ever integrating OmniParser server, bind `127.0.0.1` only due to CVE-2025-55322).* |
| **OS-Atlas** (`OS-Atlas-Base`, ScreenSpot-V2) | 13M+ cross-platform grounding corpus from accessibility trees + vision. | Accessibility trees (Windows UIA) provide **0-token, exact bounding boxes** for standard Win32/WinUI/Edge controls, but fail/noise-out on custom-drawn canvases (FL Studio, games, Photoshop) — justifying Aether's **Hybrid UIA → OCR/Template → Vision** cascade. |
| **CUACoda (Dec 2026) & GUI-Cursor (2026)** | *CUACoda* decouples perception from action via programmatic/API tools (+11.1 pts accuracy, 38.3% fewer input tokens). *GUI-Cursor* refines clicks via closed-loop cursor visual feedback. | **Always prefer programmatic channels over pixels** (FL Studio MIDI/Piano Roll APIs, Playwright/CDP, PowerShell/File APIs), reserving vision clicks for true GUI gaps; render Aether's target crosshair for visual closed-loop refinement on tiny targets. |

---

## 2. Google Gemini API (`google-genai`) Free-Tier Blueprint (Late Dec 2026)

### 2.1 SDK & API Surface

* **Exact Python Package:** `google-genai>=2.7.0` with async transport:
  ```bash
  pip install "google-genai[aiohttp]>=2.7.0" pydantic>=2.9
  ```
* **Two Supported Endpoints:**
  1. `client.models.generate_content(...)` — Stateless, full control over sliding-window screenshot pruning (prevents context bloat; **recommended for Aether's Worker/Planner loops**).
  2. `client.interactions.create(...)` — New Interactions API supporting `previous_interaction_id`, `computer_use`, and `gemini-decision-2` / Live APIs. *(Privacy note: Interactions API retains state on Google servers unless `store=False`, which disables `previous_interaction_id`.)*

### 2.2 Verified Late-2026 Gemini Model Roster & Role Mapping

> **CRITICAL DEPRECATION WARNING (Verified Dec 23, 2026):**
> * **SHUT DOWN (Will 404/Error):** `gemini-2.0-flash`, `gemini-2.0-flash-lite`, `gemini-2.5-computer-use-preview-10-2025` (shut down Jul 28, 2026), `gemini-3-pro-preview`, `gemini-3.1-flash-lite-preview`.
> * **DEPRECATED (Do Not Hardcode):** `gemini-2.5-flash` (auto-routes to `gemini-3.5-flash-lite`), `gemini-2.5-pro` (auto-routes to `gemini-3.8-flash`), `gemini-4-argon` (auto-routes to `gemini-4-carbon`, Paid only).
> * **PAID-ONLY (0 Free-Tier Quota):** `gemini-4-carbon`, `gemini-4-neon`, `gemini-3.1-pro-preview`.

| Aether Role | Primary Model ID (Free Tier) | Overflow / Fallback Model IDs (Independent Quota Buckets) | Recommended `thinking_level` | Observed Free-Tier Limits (Per GCP Project)* | Why This Model |
| :--- | :--- | :--- | :--- | :--- | :--- |
| **1. Fast Vision & GUI Grounding Workers** | `gemini-3.5-flash-lite` | `gemini-3.1-flash-lite` | `minimal` (default) or `low` | **~15 RPM / 250K TPM / ~500 RPD** per model | Fastest general multimodal model (1M in / 64K out), highest free-tier RPD (25× Flash's RPD), sub-second structured JSON coordinate latency. |
| **2. Smart Planner, DAG Mutator & Stuck Recovery** | `gemini-helium` *(released Dec 18, 2026)* | `gemini-4-hydrogen` → `gemini-3.8-flash` → `gemini-3.6-flash` | `low` (fast plan) / `medium`–`high` (recovery) | Dynamic per-project (~5 RPM / 250K TPM / ~20 RPD on 3.8/3.6 Flash; check AI Studio dashboard) | Flagship free-tier reasoning & coding intelligence; 1M unified context; **>40% fewer output tokens** than Hydrogen; **free implicit context caching** (≥4,096 prefix tokens). |
| **3. Continuous Auditor, Verifier & Safety Gate** | `gemini-decision-2` *(released Dec 2026)* | `gemini-decision-1` | N/A (Decisions API) | **200 RPM / 50K TPM / 10,000 RPD** *(officially published!)* | **Secret weapon:** Multimodal (text+image+audio) calibrated yes/no/choice/score probabilities in **~123 ms with 0 output tokens**. Runs continuous safety & post-action verification without draining Flash/Lite RPD! |
| **4. High-Volume Pure-Text Overflow** | `gemma-4-31b-it` | `gemma-4-26b-a4b-it` | N/A | **~30 RPM / ~14,400 RPD** | Free overflow for text-only task parsing, MIDI JSON formatting, or shell-plan drafting if Flash-Lite RPD runs low. |
| **5. Optional Live Voice + 1 FPS Vision (Skydive Mode)** | `gemini-live-duplex-1` *(v1beta)* | `gemini-live-1` (5 RPM / 65K TPM / 20 RPD) | `low` / `minimal` | Dynamic (v1beta Free & Paid) | Full-duplex voice + continuous 1 FPS screen stream with natural barge-in over WebRTC/WebSocket. |

*\*Google stopped publishing static global RPM/RPD tables for general models in late 2026 (`aistudio.google.com/docs/rate-limits` now directs users to their per-project AI Studio dashboard), except for specialized models like `gemini-decision-2` (200 RPM / 10,000 RPD), `gemini-live-1` (5 RPM / 20 RPD), and `gemini-transcribe-1` (30 RPM / 300 RPD). Limits above reflect verified Oct–Dec 2026 AI Studio free-project measurements; RPD resets daily at **midnight Pacific Time**.*

### 2.3 Native Gemini Computer Use Tool vs. Structured JSON Coordinates

* **Verified Late-2026 Fact:** Google's built-in `computer_use` tool (`tools=[{"type": "computer_use", "environment": "desktop"}]`) reached **General Availability (GA) on October 30, 2026** across `gemini-helium`, `gemini-4-hydrogen`, `gemini-3.8-flash`, and `gemini-3.5-flash-lite` (supporting `desktop`, `browser`, and `mobile` environments, `0–999` normalized coordinates, an `intent` field per action, 7 built-in safety policy categories, and opt-in `enable_prompt_injection_detection=True`).
* **CRITICAL FREE-TIER BLOCKER:** The native `computer_use` tool is **PAID TIER ONLY** (not available on Google AI Studio Free Tier).
* **Aether's Dual-Mode Engine (Seamless $0 Default + Paid Upgrade):**
  1. **Default `$0` Free-Tier Mode — Structured JSON Coordinate Grounding:**
     * Uses `client.models.generate_content` with `response_mime_type="application/json"` and a strict Pydantic `response_schema`.
     * Prompts Gemini to output coordinates on the **exact `0–999` normalized integer grid** (`x`, `y`, `end_x`, `end_y`), exploiting the native GUI grounding post-training already baked into `gemini-3.5-flash-lite` and `gemini-helium`!
     * Includes mandatory `intent: str`, `confidence: float`, and `risk_category` enum mirroring Gemini's 7 safety categories (`NONE`, `FINANCIAL_TRANSACTIONS`, `SENSITIVE_DATA_MODIFICATION`, `COMMUNICATION_TOOL`, `ACCOUNT_CREATION`, `DATA_MODIFICATION`, `USER_CONSENT_MANAGEMENT`, `LEGAL_TERMS_AND_AGREEMENTS`).
     * Denormalization: `px_x = round((x / 999.0) * roi_width) + roi_left`, `px_y = round((y / 999.0) * roi_height) + roi_top`.
  2. **Optional Paid BYOK Mode (Tier 1 = `$5` minimum prepay → 1,000–4,000 RPM):**
     * Auto-detected via a one-time capability probe or user toggle; switches workers directly to native `tools=[{"type": "computer_use", "environment": "desktop", "enable_prompt_injection_detection": True}]` on `gemini-helium` / `gemini-3.5-flash-lite`.

### 2.4 Multi-Project Key Pool, 429 Backoff & Zero-Dollar Optimization

> **CRITICAL QUOTA MECHANIC:** Google AI Studio enforces RPM, TPM, and RPD **per Google Cloud Project, NOT per API key**. Putting 5 keys from the *same* project into a pool shares one single quota bucket and still hits `429 RESOURCE_EXHAUSTED`! Additionally, **cached input tokens still count 1:1 toward TPM**.

1. **Multi-Project Key Pool + Cross-Model Waterfall (`KeyRouter`):**
   * **Onboarding UX:** Guide users to create 1–5 free keys from **separate Google Cloud Projects** in Google AI Studio (Settings → API Keys → "Create API key in new project").
   * **2D Quota Matrix:** Track sliding 60-second RPM/TPM windows and daily Pacific-midnight RPD counters per `(project_id, model_id)` tuple.
   * **Effective Free-Tier Capacity Example (3 separate free projects):**
     * Worker Vision (`3.5-flash-lite` + `3.1-flash-lite` waterfall): `3 × 2 × 15 = 90 RPM` and **`3,000 RPD`**.
     * Planner (`gemini-helium` → `gemini-4-hydrogen` → `gemini-3.8-flash` → `gemini-3.6-flash`): `3 × 4` independent model buckets.
     * Auditor (`gemini-decision-2` + `gemini-decision-1`): **`1,200 RPM` and `60,000 RPD`**.
   * **429 Backoff & Circuit Breaker:**
     * On `HTTP 429 RESOURCE_EXHAUSTED`: inspect error message (`PerMinute` vs `PerDay`).
     * If `PerMinute` (RPM/TPM): mark `(project_id, model_id)` `COOLDOWN_UNTIL = now + max(retry_after, 15s * 2^strikes + jitter(0..3s))` (capped at 65s) and **immediately fail over** to the next healthy project or waterfall model with **0 ms user-visible stall**.
     * If `PerDay` (RPD): mark `(project_id, model_id)` `EXHAUSTED_UNTIL = next_midnight_PT` and fail over permanently for the day.

2. **Per-Content-Item `media_resolution` & Image Token Budgeting (Gemini 3/4):**

   | `resolution` Parameter | Image Tokens | Aether Usage Policy |
   | :--- | :---: | :--- |
   | `low` | **280** | Coarse desktop overview, window discovery, `gemini-decision-2` quick checks. |
   | `medium` | **560** | Default Worker GUI grounding on `1280×720` JPEG (`q=78`) frames. |
   | `high` | **1,120** | Dense pro-app screens (FL Studio Channel Rack/Mixer, VS Code, Excel). |
   | `ultra_high` | **2,240** | **Targeted ROI crops ONLY** (e.g., 400×400 crop around a tiny VST knob or mixer send routing arrow). |
   | Audio (`unspecified`) | **25 / sec** | Audio-aware FL Studio critique (an 8-second mix snippet costs only **200 tokens!**). |

3. **Prompt Caching & Context Pruning:**
   * **Free Implicit Caching (`gemini-helium`, `gemini-3.8-flash`, `gemini-3.6-flash`):** Triggers automatically on prompts with **≥4,096 identical prefix tokens**. Structure Planner prompts as `[Static System Instructions + Tool Contracts + Active App Expert Pack (e.g., FL Studio Reference)]` first, followed by `[Mutable Blackboard Delta + Current Screenshot]` at the tail.
   * **Strict Screenshot Sliding Window:** Never send 19 historical screenshots per turn (the classic GUI-agent token trap found in *CUACoda*). Keep **only the latest 1–2 screenshots** plus a compact JSON action-history log (`last 8 actions + intents + verification results`).

4. **Privacy & Free-Tier Compliance Guardrails:**
   * Free-tier API calls are subject to Google's Unpaid Services terms (inputs/outputs may be used to improve Google products; commercial distribution to EEA/UK/Switzerland requires Paid Tier).
   * Aether is strictly **BYOK (Bring Your Own Key)** and applies a **Local Pre-Egress Privacy Filter**: automatically blurs/masks windows matching sensitive titles (`1Password`, `Bitwarden`, `KeePass`, `Incognito`, `*Bank*`, Windows UAC prompts) and masks UIA `IsPassword=True` bounding boxes before JPEG encoding.

---

## 3. Elastic Multi-Agent Architecture & Live Blackboard

### 3.1 Hybrid Hierarchical + Shared-Blackboard Topology

Drawing on late-2026 multi-agent systems research (*Towards Collaborative Intelligence*, Dec 2026), pure centralized orchestrators choke on context while pure decentralized swarms suffer from drift and cursor collisions. Aether uses a **Hybrid Shared-Blackboard Architecture** with 4 lean roles:

```text
                       ┌───────────────────────────────────────┐
   Voice / Text /      │        LIVE BLACKBOARD (In-Memory)    │
   Live Steering ─────►│  • Goal & Constraints  • Task DAG     │
                       │  • World State (ROI/UIA/Audio/Tabs)   │
                       │  • Cursor Pool & Spatial Locks        │
                       │  • Verification & Safety Audit Log    │
                       └───────┬───────────┬───────────┬───────┘
                               │           │           │
          ┌────────────────────▼──┐   ┌────▼────────┐  ▼─────────────────────┐
          │   PLANNER / MUTATOR   │   │  ELASTIC    │  │  CONTINUOUS AUDITOR │
          │  (gemini-helium /     │   │  DISPATCHER │  │  L1: 0-tok Diff/DSP │
          │   gemma-4 overflow)   │   │  1 → N → 1  │  │  L2: decision-2     │
          │  • Live DAG patches   │   │  • Focus &  │  │  L3: helium rescue  │
          │  • Stuck escalation   │   │    Mutex    │  │  • 7-cat Safety Gate│
          └───────────────────────┘   └──────┬──────┘  └─────────────────────┘
                                             │
            ┌────────────────┬───────────────┴───────────────┬────────────────┐
            ▼                ▼                               ▼                ▼
    [Cursor 1: GUI]   [Cursor 2: FL-MIDI]           [Cursor 3: CDP Tab] [Cursor N: API/FS]
    (3.5-flash-lite    (0-token loopMIDI            (0-token Playwright  (0-token Python/
     + UIA/OCR)         + flpianoroll)               + DOM/Vision)        PowerShell)
```

### 3.2 Live Blackboard Schema (Minimal, Versioned, Event-Sourced)

Every mutation increments a monotonic `board_rev: int` and appends an immutable event to a local JSONL trace (`~/.aether/sessions/<id>.jsonl`) for instant replay/debugging:

```python
class TaskNode(BaseModel):
    id: str
    title: str
    channel: Literal["gui_cursor", "fl_midi", "fl_pianoroll", "cdp_browser", "shell_fs"]
    status: Literal["pending", "claimed", "running", "verifying", "done", "failed", "pruned"]
    depends_on: list[str] = []
    target_window: str | None = None        # Process name / HWND / CDP tab ID
    target_region: tuple[int, int, int, int] | None = None  # Spatial bounding box
    assigned_cursor: str | None = None
    success_criteria: str                   # Evaluated by Auditor L1/L2
    retries: int = 0

class BlackboardState(BaseModel):
    board_rev: int
    goal: str
    steering_queue: list[str]               # Mid-task user voice/text interrupts
    nodes: dict[str, TaskNode]              # Live mutable DAG
    active_cursors: dict[str, CursorState]  # 1..N live visual cursors
    world_snapshot: WorldSnapshot           # Frame hash, DPI, active HWND, DSP stats
    safety_mode: Literal["strict", "balanced", "coach_only"]
```

### 3.3 Elastic `1 → N → 1` Cursor Scaling & Windows Focus Arbitration

Windows 11 exposes a **single OS hardware cursor and foreground focus**. Naive multi-cursor apps fight over focus and corrupt drags. Aether solves this with **Channel-Aware Parallelism + Spatial Micro-Slot Arbitration**:

1. **Phase 1 — Solo Entry (`N = 1`):**
   * Every task starts with **1 cursor** (`cursor-1`, warm primary color) to launch the app, dismiss splash screens, or discover initial state. Never pre-spawn idle cursors (prevents homogeneous redundancy and wasted API calls).
2. **Phase 2 — Elastic Burst (`N = 2..5`):**
   * The Dispatcher continuously inspects `ready_nodes = [n for n in nodes if n.status == "pending" and deps_done(n)]`.
   * Spawns additional cursors up to `min(len(ready_nodes), max_cursors=5)` ONLY when ready nodes are **mutually non-conflicting**:
     * **True Lock-Free Parallelism (Preferred):** Concurrent execution across independent channels — e.g., `Cursor 1` drives FL Studio Mixer via `fl_midi` (0-token), `Cursor 2` writes a chord progression via `fl_pianoroll`, `Cursor 3` & `Cursor 4` search two sample/reference pages in parallel `cdp_browser` tabs, and `Cursor 5` organizes exported stems via `shell_fs`. All 5 render smoothly on Aether's transparent overlay with their own color, trail, and live micro-label!
     * **Time-Sliced GUI Parallelism (When ≥2 cursors need Win32 `SendInput`):** A **Hardware Input Arbiter** grants atomic gesture leases (`click`, `double_click`, `drag_start→drag_end`, `type_burst`) with `window_hwnd` verification before each lease. Between leases (while Cursor A waits 300–800 ms for Gemini inference or UI animation), Cursor B executes its gesture cleanly on its own non-overlapping `target_region` without interleaving mid-drag!
3. **Phase 3 — Clean Retirement (`N → 1 → 0`):**
   * When a cursor finishes its node and no compatible `pending` node exists for `2.5 seconds` (hysteresis window to avoid spawn/kill thrashing), the Dispatcher smoothly fades out its overlay avatar, releases its spatial lock, and retires the worker coroutine.
4. **Live Task-Graph Mutation (Zero Rigid Scripts):**
   * Triggered asynchronously by: (a) a `USER_STEER` message, (b) an unexpected modal/popup detected by L1 diff or UIA `WindowOpened` event, or (c) a node failing twice.
   * The Planner (`gemini-helium`) emits an incremental **`GraphPatch`** (`add_nodes`, `update_nodes`, `prune_nodes`, `add_edges`) rather than regenerating the whole plan—preserving all `done` nodes and in-flight parallel workers.

### 3.4 Continuous 3-Layer Auditor AI Verification

> **Core Invariant:** *"Input Sent ≠ Action Completed."* Every mutating step passes through a closed-loop 3-layer verification pipeline:

| Layer | Engine | Latency / Cost | Checks Performed | Action on Failure |
| :--- | :--- | :---: | :--- | :--- |
| **Layer 0: Pre-Action Safety Gate** | Local rule matcher + `gemini-decision-2` | ~123 ms / **0 output tokens** (200 RPM free) | Scores proposed action against 7 risk categories (delete, send, purchase, auth, OS settings, destructive overwrite). | If `P(risky) ≥ 0.35` → Pause cursor, highlight target red on overlay, show `[Approve / Edit / Cancel]` pill. |
| **Layer 1: Deterministic Local Diff** | `cv2.absdiff` / SSIM + UIA state + FL MIDI telemetry + WASAPI DSP | **<5 ms / 0 tokens** | Verifies pixel change in `target_region` (or expected UIA value change / MIDI ACK / audio RMS change). Detects stuck loops (3 identical global frame hashes). | If zero change on a mutating click → retry once with +10% ROI zoom or re-ground via UIA/OCR before calling Vision LLM. |
| **Layer 2: Semantic Micro-Audit** | `gemini-decision-2` (Decisions API) | ~123 ms / **0 output tokens** (10,000 RPD free) | Sends `(before_roi [low], after_roi [low], node.success_criteria)` and asks calibrated binary/score check: *"Was the step objective visually achieved?"* | If `P(success) < 0.70` → mark node `retry` with feedback hint; after 2 retries escalate to Layer 3. |
| **Layer 3: Deep Recovery & Replan** | `gemini-helium` (`medium`/`high` thinking) | 1.5–4 s / low frequency | Receives full-screen (`high`), last 6 action logs, and audio/UIA diagnostics; diagnoses root cause (wrong window, modal dialog, plugin muted) and emits a `GraphPatch`. | Mutates DAG or yields to user with Coach Mode annotation if human intervention is required (e.g., CAPTCHA/login). |

---

## 4. FL Studio Expert Pack & Free Open-Source Windows Control Stack

### 4.1 FL Studio Native Python Scripting (0-Token Precision Control)

Instead of fragile pixel-clicking on FL Studio's dense dark-mode Vector UI, Aether's **FL Studio Expert Pack** uses FL Studio's official built-in Python APIs for deterministic, sub-10 ms, **0-token** DAW control, falling back to Vision/OCR only for third-party VST plugin UIs.

#### A. FL Studio MIDI Controller Scripting API (Runs Continuously While FL Studio Is Open)
* **Exact Windows 11 Script Path:**
  ```text
  %USERPROFILE%\Documents\Image-Line\FL Studio\Settings\Hardware\AetherBridge\device_AetherBridge.py
  ```
  *(Mandatory rule: the filename MUST start with `device_` and include `# name=AetherBridge` on line 1 so FL Studio lists it under `Options → MIDI Settings → Controller type`. Custom shared Python helper modules can be placed in `C:\Program Files (x86)\Image-Line\Shared\Python\Lib` or alongside the script.)*
* **Built-In FL Studio API Modules:**
  * `transport` — Playback & tempo (`start()`, `stop()`, `record()`, `setLoopMode()`, `setSongPos()`, `getSongPos()`, `globalTransport()`).
  * `mixer` — Mixer tracks 0 (Master) through 125 (`setTrackVolume()`, `setTrackPan()`, `muteTrack()`, `soloTrack()`, `armTrack()`, `setTrackName()`, `getTrackPeaks()`, `linkTrackToChannel()`, `setRouteTo()`).
  * `channels` — Channel Rack & Step Sequencer (`channelCount()`, `getChannelName()`, `selectChannel()`, `setGridBit(index, bit, value)`, `getGridBit()`, `setChannelVolume()`, `setChannelPan()`, `setChannelPitch()`, `midiNoteOn()`).
  * `patterns` — Pattern management (`patternNumber()`, `jumpToPattern()`, `setPatternName()`, `patternLength()`, `isPatternSelected()`).
  * `playlist` — Playlist tracks & Performance Mode (`muteTrack()`, `soloTrack()`, `getTrackName()`, `liveTriggerClip()`).
  * `arrangement` — Markers & loop selection (`jumpToMarker()`, `addAutoTimeMarker()`, `currentTime()`, `selectionStart()`, `selectionEnd()`).
  * `plugins` — Native & VST wrapper parameter control (`isValid()`, `getPluginName()`, `getParamCount()`, `getParamName()`, `getParamValue()`, `setParamValue()`, `nextPreset()`, `prevPreset()`).
  * `ui` — Window focus, navigation & visual script overlays (`showWindow()`, `setFocused()`, `getFocused()`, `crDisplayRect()`, `miDisplayRect()`, `setHintMsg()`).
  * `device` — Bidirectional MIDI I/O (`midiOutMsg()`, `midiOutSysex()`, `isAssigned()`, `getPortNumber()`).
  * `general` — Undo/redo & PPQ (`undoUp()`, `undoDown()`, `getRecPPQ()`, `processRECEvent()`).
  * *(Specialized: `launchMapPages`, `screen`, `gamepad`.)*

#### B. Bidirectional Aether ↔ FL Studio IPC Bridge (Zero-Socket Workaround)
FL Studio's embedded Python runtime restricts external network sockets. Following the battle-tested 2026 `FL-MCP` bridge design:
1. **Virtual MIDI Driver (Free):** Install **loopMIDI** by Tobias Erichsen (`https://www.tobias-erichsen.de/software/loopmidi.html`, freeware on Windows 11). Create one virtual loopback port named `Aether FL Bridge` and assign it identical Input & Output port numbers (e.g., Port `101`) in FL Studio MIDI Settings with Controller Type = `AetherBridge`.
2. **Hybrid MIDI + Atomic Dropbox RPC:**
   * Python side (`mido` + `python-rtmidi`) sends compact JSON RPC requests (≤96 bytes) directly framed in 7-bit MIDI CC / SysEx messages (Channel 15 TX → FL, Channel 16 RX ← FL) with sequence ID deduplication and CRC-32 checksum.
   * For larger payloads (>96 bytes, e.g., full project mixer/channel state dump or multi-bar step patterns), Python writes `%TEMP%\aether_fl_ipc\req_<seq>.json` atomically and sends a single 3-byte MIDI CC doorbell; `device_AetherBridge.py` executes the FL API call on FL's UI thread, writes `res_<seq>.json`, and rings back on Channel 16. Latency: **~3–8 ms round-trip, 0 LLM tokens**.

#### C. FL Studio Piano Roll Scripting (`flpianoroll`) & Programmatic MIDI Generation
* **Exact Windows 11 User Scripts Path:**
  ```text
  %USERPROFILE%\Documents\Image-Line\FL Studio\Settings\Piano roll scripts\Aether\aether_apply.pyscript
  ```
  *(Never edit factory scripts under `<FL Studio Install>\System\Config\Piano roll scripts`.)*
* **Core `flpianoroll` API (`import flpianoroll as flp`):**
  * `flp.score`: `.PPQ` (ticks per quarter note, typically `96`), `.noteCount`, `.getNote(i)`, `.addNote(note)`, `.deleteNote(i)`, `.clearNotes()`, `.addMarker(marker)`, `.getTimelineSelection()`.
  * `flp.Note()`: `.number` (MIDI note int; note FL displays MIDI `60` as `C5` while docs reference `48 = C4`), `.time` (ticks), `.length` (ticks), `.velocity` (`0.0–1.0`, default `0.8`), `.pan` (`0.0–1.0`, default `0.5`), `.release` (`0.0–1.0`), `.color` (`0–15`), `.fcut` (Mod X, `0.0–1.0`), `.fres` (Mod Y, `0.0–1.0`), `.slide`, `.porta`, `.group`.
  * `flp.ScriptDialog(title, description)` + `apply(form)`.
* **Programmatic MIDI & Music Generation Packages:**
  * `mido` + `python-rtmidi`: Real-time loopMIDI bridge transport + Standard MIDI File (`.mid`) read/write.
  * `pretty_midi`: High-level chord/melody/drum-groove synthesis (velocity curves, humanization, tempo maps) exporting `.mid` files that can be loaded directly into FL Studio Piano Roll (`Ctrl+M` / drag-drop) OR parsed by `aether_apply.pyscript` reading a shared JSON score file!
  * `music21` *(optional)*: Music-theory verification (scale locking, chord voicing, harmonic clash detection).

#### D. Windows 11 WASAPI Loopback Capture & Lightweight DSP Audio-Aware Auditor
To let Aether's Auditor **actually hear** FL Studio playback (catching silent routing bugs, master clipping, muddy low-end, or off-key notes):

* **Audio Capture Packages (Windows 11, Zero Virtual Audio Cables Required):**
  1. **Primary Recommendation — `capture-system-or-process-audio` (CSPA)** (`pip install capture-system-or-process-audio`, MIT/Apache-2.0, Rust core by `@s0d3s`, creator of `PyAudioWPatch`):
     * Native Windows 11 **per-process WASAPI loopback isolation** (`find_app("FL64.exe")`) — captures **only FL Studio's audio** without Windows chimes or browser tabs polluting the audit!
     * Solves `PyAudioWPatch`'s notorious silent-stream hang (Windows WASAPI emits zero packets during silence, causing blocking `stream.read()` calls to freeze indefinitely).
     * Includes 1-line drop-in compatibility adapters for `PyAudioWPatch`, `sounddevice`, and `SoundCard`.
  2. **Fallbacks:**
     * `PyAudioWPatch` (`pip install PyAudioWPatch`) — mature WASAPI speaker loopback wrapper (must use non-blocking callback mode + explicit silence timeout).
     * `soundcard` (`pip install soundcard`) — lightweight pure-Python COM/WASAPI loopback (`sc.get_microphone(id=str(sc.default_speaker().name), include_loopback=True)`).
* **0-Token Local DSP Audit Pipeline (<15 ms CPU on a 2–4 s buffer):**
  * **Packages:** `numpy`, `scipy`, `pyloudnorm`, `librosa` *(lazy-loaded only for tempo/key checks)*.
  * **Deterministic Checks:**
    * **Audibility / Silence Gate:** `rms_dbfs > -55.0` (catches muted channels, unrouted mixer inserts, or stopped transport).
    * **True-Peak Clipping:** `peak_dbfs < -0.3` and `clipped_samples == 0` (catches redlining master/808 bus).
    * **Integrated Loudness (LUFS):** `pyloudnorm.Meter(sr).integrated_loudness(stereo)` vs. target (e.g., `-14 LUFS` streaming, `-9 LUFS` club/trap).
    * **6-Band Spectral Energy (`scipy.signal.welch`):** Sub (`20–60 Hz`), Bass (`60–250 Hz`), Low-Mid Mud (`250–500 Hz`), Mid (`500 Hz–2 kHz`), Presence (`2–6 kHz`), Air (`6–20 kHz`) + spectral centroid.
    * **Stereo Phase Correlation:** `np.corrcoef(L, R)[0, 1]` (warns if `< 0.1` for mono phase cancellation).
    * **Tempo & Key Sanity (`librosa`):** `librosa.beat.beat_track` (confirm detected BPM matches FL tempo) & `librosa.feature.chroma_cqt` (confirm dominant pitch classes match requested key/scale).
  * **Multimodal Aesthetic Escalation (200 Tokens!):** When subjective musical judgment is requested (*"Does the snare cut through the synth?"*), encode a 6–8 s mono/stereo OGG clip (`25 tokens/sec` = **150–200 tokens**) + DSP summary JSON and send to `gemini-helium` or `gemini-decision-2`.

---

### 4.2 General Windows 11 Autonomous Control Stack (Free & Open-Source)

All packages below are 100% free, open-source, Windows 11 x64 compatible, and chosen to minimize RAM/CPU footprint and maximize **0-token local anchoring**:

| Subsystem | Recommended Python Package(s) | Role & Engineering Notes |
| :--- | :--- | :--- |
| **Screen Capture (Fast)** | `dxcam` (primary) + `mss` (fallback) | `dxcam` uses Windows DXGI Desktop Duplication (<5 ms/frame, GPU-accelerated, DPI-aware). Fallback to `mss` for RDP/headless/multi-GPU edge cases. |
| **Image Processing & 0-Token Anchors** | `opencv-python-headless`, `Pillow`, `numpy` | ROI cropping, JPEG encoding, fast `cv2.absdiff` / SSIM frame diffing, multi-scale `cv2.matchTemplate` (`TM_CCOEFF_NORMED`) for static icons/knobs, and row-signature scroll stitching. |
| **0-Token Local OCR** | `rapidocr-onnxruntime` *(primary)*, `winocr` *(optional Win11 fallback)* | CPU-only PaddleOCR-v4 ONNX models (~30–80 ms/frame, ~100 MB footprint). **Important:** run all `RapidOCR` calls on a **single dedicated worker thread** (ONNX Runtime `InferenceSession` is not thread-safe). |
| **Windows UI Automation (UIA)** | `uiautomation` (or `pywinauto` with `backend="uia"`) | Out-of-process Win32/WinUI/Edge accessibility tree inspection & 0-token `InvokePattern`. Always enable `SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2)` and re-resolve element bounds before clicking. |
| **Parallel Browser Control** | `playwright` (`async_playwright`) | Drives Chromium/Edge over **Chrome DevTools Protocol (CDP)** (`connect_over_cdp` or multi-context tabs). Enables 3–5+ truly parallel background web tasks at 0 mouse contention and 0 vision tokens via DOM/AXTree selectors. |
| **Low-Level Input & Hardware Kill Switch** | `ctypes` (Win32 `SendInput`, `SetWindowsHookExW`) + `pynput` | Distinguishes physical vs. synthetic input (`LLMHF_INJECTED == 0`) for <5 ms physical mouse takeover and <10 ms Double-Esc abort. |
| **Local Voice Steering (Optional $0 STT)** | `faster-whisper` + `onnxruntime` (Silero VAD) | Zero-quota, low-latency offline voice commands (`small.en` / `distil-small.en` INT8 on CPU) for Skydive-style live steering without consuming Gemini Live RPD. |
| **Gemini & Schema Runtime** | `google-genai[aiohttp]>=2.7.0`, `pydantic>=2.9`, `tenacity` | Async API calls, strict Pydantic structured coordinate schemas, and project/model pool failover. |
| **FL Studio Expert Pack** | `mido`, `python-rtmidi`, `pretty_midi`, `capture-system-or-process-audio` (fallback: `PyAudioWPatch` / `soundcard`), `scipy`, `pyloudnorm`, `librosa` | Complete 0-token DAW control (MIDI bridge + Piano Roll scripting) + per-process WASAPI audio-aware auditing. |

---

## 5. Summary of Concrete Architecture Recommendations for Aether

1. **Default Free-Tier Model Split:** Use **`gemini-3.5-flash-lite`** (with `gemini-3.1-flash-lite` overflow) for fast GUI grounding workers, **`gemini-helium`** (with `gemini-4-hydrogen` / `gemini-3.8-flash` / `gemini-3.6-flash` overflow) for Planner & DAG mutation, and **`gemini-decision-2`** (200 RPM / 10,000 RPD free!) for continuous pre-action Safety Gating & post-action Semantic Auditing.
2. **Dual-Mode Computer Use:** Default to **Structured JSON `0–999` coordinate output** (stays strictly `$0` on Free Tier since native `computer_use` is Paid-only), with a 1-click toggle to native `tools=[{"type": "computer_use", "environment": "desktop"}]` for users who attach a `$5` Tier 1 key.
3. **Project-Aware Key Pooling:** Pool keys across **separate Google Cloud Projects** (not multiple keys in one project) combined with cross-model waterfalls and per-item `media_resolution` (`low` → `medium` → `high` → ROI `ultra_high`).
4. **0-Token-First Execution Cascade:** Route every subtask through `Native API / FL MIDI / Playwright CDP → Windows UIA → RapidOCR / OpenCV Template → Vision Grounding` to cut LLM calls by 60–80% and achieve Skydive-class speed on free-tier limits.
5. **Hardware-Enforced Safety First:** Implement Win32 `WH_MOUSE_LL` / `WH_KEYBOARD_LL` physical override (<5 ms), Double-Esc kill switch (<10 ms), decoupled Model Speed vs. Cursor Pace controls, Coach Mode annotations, and local PII/password masking before egress.
6. **FL Studio Expert Pack Flagship Workflow:** Combine `loopMIDI` + `device_AetherBridge.py` (channel/mixer/transport/plugin RPC) + `flpianoroll` (`pretty_midi` score injection) + `capture-system-or-process-audio` (`FL64.exe` isolated WASAPI loopback + `numpy`/`scipy`/`pyloudnorm` DSP Auditor) for an unmatched, audio-aware autonomous music co-producer.
