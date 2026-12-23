# Aether — System Architecture & Module Interface Specification

> **Single Source of Truth:** `aether/models.py` and `aether/config.py`  
> **Runtime:** Python 3.11+ · PySide6 (Qt6) · `google-genai[aiohttp]>=2.7.0` · Pydantic v2  
> **Target OS:** Windows 11 (22H2+ primary, 21H2 fallback), with cross-platform import/test safety on Linux/macOS.

---

## 1. Repository Layout & Worker Ownership

```text
aether/
├── docs/
│   ├── RESEARCH_AI_AND_AGENTS.md
│   ├── RESEARCH_WIN11_UI.md
│   └── ARCHITECTURE.md              # (architect) This interface contract
├── aether/
│   ├── __init__.py                  # (architect) Package exports & version
│   ├── models.py                    # (architect) Pydantic v2 models + Enums
│   ├── config.py                    # (architect) Persistent config + .env + key masking
│   ├── app.py                       # (integrator) DPI-v2 boot + Qt/Swarm wiring + tray
│   ├── platform/                    # (win-platform) Native Win11 DWM, Capture, UIA, Input, Hooks, Audio
│   │   ├── __init__.py
│   │   ├── dpi.py
│   │   ├── dwm.py
│   │   ├── capture.py
│   │   ├── uia.py
│   │   ├── input_engine.py
│   │   ├── hooks.py
│   │   └── audio.py
│   ├── core/                        # (core-swarm) Gemini pool, Blackboard, Planner, Auditor, Workers
│   │   ├── __init__.py
│   │   ├── key_pool.py
│   │   ├── gemini_client.py
│   │   ├── blackboard.py
│   │   ├── arbiter.py
│   │   ├── planner.py
│   │   ├── auditor.py
│   │   ├── worker.py
│   │   └── orchestrator.py
│   ├── experts/                     # (experts-pack) Pluggable Expert Pack Registry + Packs
│   │   ├── __init__.py
│   │   ├── registry.py
│   │   └── packs/
│   │       ├── fl_studio/
│   │       │   ├── manifest.json
│   │       │   ├── knowledge.md
│   │       │   ├── tools.py
│   │       │   ├── device_AetherBridge.py
│   │       │   └── aether_apply.pyscript
│   │       ├── general_windows/
│   │       ├── browser_research/
│   │       └── code_studio/
│   └── ui/                          # (ui-liquid) PySide6 Liquid Glass UI + Overlay + Qt Bridge
│       ├── __init__.py
│       ├── theme.py
│       ├── icons.py
│       ├── physics.py
│       ├── overlay.py
│       ├── dock.py
│       ├── spotlight.py
│       ├── settings_dialog.py
│       └── bridge.py
├── pyproject.toml / requirements.txt
└── tests/
```

---

## 2. Core Contracts (`aether/models.py` & `aether/config.py`)

All cross-module payloads MUST use the Pydantic v2 models in `aether.models`:
- **Enums:** `CursorState`, `CursorRole`, `ExecutionChannel`, `ModelEffort`, `ActionPace`, `SpeedMode`, `TaskStatus`, `RiskLevel`.
- **Visuals:** `CursorSnapshot`, `AnnotationMark`, `CURSOR_PALETTE` (8 luminous dark-glass cursor accents).
- **Actions & Planning:** `AtomicAction` (`0..999` normalized grid coords auto-clamped), `ActionBatch`, `SubTask`, `TaskPlan`, `GraphPatch`.
- **Verification & Safety:** `AuditVerdict`, `SafetyPromptRequest`.
- **Perception:** `UIElementInfo`, `ScreenFrame` (includes `denormalize(nx, ny) -> (px, py)`, `normalize(px, py) -> (nx, ny)`, `format_uia_compact()`).
- **Experts & Events:** `ExpertPackInfo`, `SwarmEvent`.
- **Config (`aether.config`):** `ApiKeyEntry`, `AetherConfig`, `load_config()`, `save_config(cfg)`, `get_config_dir()`, `get_config_path()`, `mask_key(key)`.
  - **Security invariant:** Never print or log raw `ApiKeyEntry.key`; always pass through `mask_key()` or `cfg.redacted_summary()`.

---

## 3. Threading & Concurrency Topology

Aether runs four isolated execution domains so UI stays locked at 60fps, `Esc+Esc` aborts in `<10 ms`, and COM/UIA never deadlocks Qt:

```text
┌──────────────────────────────┐      Qt Queued Signals (SwarmEvent)      ┌──────────────────────────────┐
│   Thread 1: Qt6 GUI Thread   │ ◄─────────────────────────────────────── │  Thread 2: Asyncio Swarm     │
│  • FloatingGlassDock         │                                          │  • SwarmOrchestrator         │
│  • SpotlightCommandBar       │ ────── loop.call_soon_threadsafe ──────► │  • LiveBlackboard / Planner  │
│  • MultiCursorOverlayManager │         (goal / steer / pause / stop)    │  • CursorWorker coroutines   │
│  • SettingsDialog            │                                          │  • GeminiClient (aiohttp)    │
└──────────────────────────────┘                                          └──────────────┬───────────────┘
                                                                                         │
          ┌──────────────────────────────────────────┬───────────────────────────────────┘
          ▼                                          ▼
┌──────────────────────────────┐           ┌──────────────────────────────┐
│ Thread 3: Win32 Hook Pump    │           │ Thread 4: COM MTA Executor   │
│  • WH_KEYBOARD_LL (Esc×2)    │           │  • CoInitializeEx(MTA)       │
│  • WH_MOUSE_LL (takeover)    │           │  • FastUIAExtractor (comtypes│
│  • Zero blocking / <5ms      │           │  • DXGI/mss capture + WASAPI │
└──────────────────────────────┘           └──────────────────────────────┘
```

**Critical Rules:**
1. Call `enable_per_monitor_dpi_v2()` BEFORE importing/creating `QApplication`.
2. Never call Win32 UIA (`comtypes`) or blocking capture on the Qt GUI thread.
3. Never set `Qt.WA_TranslucentBackground` on DWM Acrylic or `WDA_EXCLUDEFROMCAPTURE` windows (breaks `SetWindowDisplayAffinity` with `ERROR_NOT_ENOUGH_MEMORY = 8`). Always use `DwmExtendFrameIntoClientArea(MARGINS(-1,-1,-1,-1))` + `Qt.WA_NoSystemBackground` + `QPainter.CompositionMode_Clear`.
4. Every `platform/` module MUST guard Win32 DLL loads behind `sys.platform == "win32"` and provide safe mock/fallback behavior on Linux/macOS so unit tests pass everywhere.

---

## 4. Exact Module Boundaries & Method Signatures

### 4.1 `aether/platform/` (`win-platform`)

#### `aether/platform/dpi.py`
```python
def enable_per_monitor_dpi_v2() -> bool: ...
def get_virtual_screen_rect() -> tuple[int, int, int, int]: ...  # (left, top, width, height)
def get_monitor_rects() -> list[tuple[int, int, int, int]]: ...  # list of (left, top, right, bottom)
```

#### `aether/platform/dwm.py`
```python
DWMSBT_MAINWINDOW = 2       # Mica (Settings)
DWMSBT_TRANSIENTWINDOW = 3  # Desktop Acrylic (Dock & Spotlight)
DWMSBT_TABBEDWINDOW = 4     # Mica Alt

def apply_liquid_glass(
    hwnd: int,
    backdrop: int = DWMSBT_TRANSIENTWINDOW,
    corner_pref: int = 2,
    dark_mode: bool = True,
    hide_dwm_border: bool = True,
) -> bool: ...

def configure_overlay_window(
    hwnd: int,
    *,
    click_through: bool = True,
    exclude_from_capture: bool = True,
    no_activate: bool = True,
) -> bool: ...

def set_capture_excluded(hwnd: int, excluded: bool = True) -> bool: ...
```

#### `aether/platform/uia.py`
```python
class UIAInspector:
    """Dedicated COM-MTA thread wrapper around CUIAutomation8 + IUIAutomationCacheRequest."""
    def __init__(self) -> None: ...
    def extract_foreground(
        self,
        monitor_rect: tuple[int, int, int, int],  # (left, top, width, height)
        max_elements: int = 100,
    ) -> tuple[str, str, list[UIElementInfo]]: ...
    # Returns (active_window_title, active_process_name, elements)
    def invoke_element(self, automation_id: str, name: str = "") -> bool: ...
    def close(self) -> None: ...
```

#### `aether/platform/capture.py`
```python
class ScreenCapturer:
    """DXGI primary (dxcam) with mss fallback, vectorized diffing, and privacy masking."""
    def __init__(
        self,
        output_idx: int = 0,
        uia_inspector: UIAInspector | None = None,
    ) -> None: ...

    def capture(
        self,
        *,
        include_uia: bool = True,
        jpeg_quality: int = 78,
        max_width: int = 1280,
    ) -> ScreenFrame: ...

    def capture_roi(
        self,
        rect: tuple[int, int, int, int],  # physical (left, top, right, bottom)
        jpeg_quality: int = 85,
    ) -> bytes: ...

    def close(self) -> None: ...
```
*Privacy requirement:* Mask bounding boxes of UIA password fields or windows matching sensitive titles (`1Password`, `Bitwarden`, `KeePass`, `Incognito`, `InPrivate`, `Bank`) before JPEG encoding.

#### `aether/platform/input_engine.py`
```python
AETHER_EXTRA_INFO = 0xAE74E801

class InputEngine:
    """Exact 40-byte x64 ctypes SendInput executor with dwExtraInfo tagging."""
    def move_to(self, px: int, py: int) -> bool: ...
    def click(self, px: int, py: int, button: str = "left", clicks: int = 1) -> bool: ...
    def drag(self, x1: int, y1: int, x2: int, y2: int, duration_ms: int = 260) -> bool: ...
    def type_text(self, text: str, pace: ActionPace = ActionPace.SMOOTH) -> bool: ...
    def press_key(self, key: str) -> bool: ...
    def hotkey(self, keys: list[str]) -> bool: ...
    def scroll(self, px: int, py: int, delta: int) -> bool: ...
    def release_all_modifiers(self) -> None: ...
    def execute_action(
        self,
        action: AtomicAction,
        frame: ScreenFrame,
        pace: ActionPace = ActionPace.SMOOTH,
    ) -> bool: ...
```

#### `aether/platform/hooks.py`
```python
class SafetyHooks:
    """Dedicated-thread WH_KEYBOARD_LL + WH_MOUSE_LL guard (<5ms kill & physical yield)."""
    def __init__(
        self,
        esc_window_s: float = 0.40,
        move_deadzone_px: float = 12.0,
    ) -> None: ...

    def start(
        self,
        on_kill: Callable[[], None],
        on_user_takeover: Callable[[], None],
        on_spotlight_hotkey: Callable[[], None] | None = None,
    ) -> None: ...

    def set_agents_active(self, active: bool) -> None: ...
    def stop(self) -> None: ...
```

#### `aether/platform/audio.py`
```python
class AudioLoopbackCapturer:
    """Windows 11 per-process/system WASAPI loopback + 0-token local DSP metrics."""
    def is_available(self) -> bool: ...
    def capture_snippet(
        self,
        *,
        process_name: str | None = None,
        duration_s: float = 2.5,
        sample_rate: int = 44100,
    ) -> tuple[bytes, dict[str, Any]]: ...
    # Returns (wav_bytes, metrics_dict) where metrics_dict contains:
    # rms_dbfs, peak_dbfs, clipped_samples, is_silent, lufs (optional),
    # stereo_correlation, bands_db (sub/bass/low_mid/mid/presence/air)
    def analyze_pcm(self, samples: Any, sample_rate: int = 44100) -> dict[str, Any]: ...
```

---

### 4.2 `aether/core/` (`core-swarm`)

#### `aether/core/key_pool.py`
```python
class KeyPool:
    """2D (project_key, model_id) quota tracker with 0ms 429 failover & cooldowns."""
    def __init__(self, config: AetherConfig) -> None: ...
    def update_config(self, config: AetherConfig) -> None: ...
    def acquire(self, model_candidates: list[str]) -> tuple[ApiKeyEntry, str]: ...
    def report_success(self, entry: ApiKeyEntry, model: str, tokens: int = 0) -> None: ...
    def report_rate_limit(
        self,
        entry: ApiKeyEntry,
        model: str,
        *,
        per_day: bool = False,
        retry_after_s: float | None = None,
    ) -> None: ...
    def get_quota_summary(self) -> dict[str, Any]: ...
```

#### `aether/core/gemini_client.py`
```python
class GeminiClient:
    """Async google-genai wrapper supporting structured JSON 0-999 grounding + Decisions API."""
    def __init__(self, key_pool: KeyPool, config: AetherConfig) -> None: ...
    def update_config(self, config: AetherConfig) -> None: ...

    async def generate_json(
        self,
        *,
        role: Literal["worker", "planner", "auditor"],
        prompt: str,
        schema: type[T],
        system_instruction: str = "",
        image_bytes: bytes | None = None,
        media_resolution: Literal["low", "medium", "high", "ultra_high"] = "medium",
        audio_bytes: bytes | None = None,
        audio_mime: str = "audio/wav",
        effort: ModelEffort | None = None,
    ) -> T: ...

    async def audit_decision(
        self,
        *,
        prompt: str,
        before_jpeg: bytes | None = None,
        after_jpeg: bytes | None = None,
        audio_bytes: bytes | None = None,
    ) -> AuditVerdict: ...

    async def close(self) -> None: ...
```
*Schema note:* Gemini strict structured output does not allow open-ended empty `object` schemas (`dict[str, Any]`). When calling Gemini with `response_schema`, `GeminiClient` MUST sanitize/adapt Pydantic schemas (e.g., represent `tool_args` or `shared_context` via JSON-string wrapper fields in the wire schema and parse back into `ActionBatch` / `TaskPlan` / `GraphPatch`).

#### `aether/core/blackboard.py`
```python
class LiveBlackboard:
    """Versioned in-memory shared state for elastic multi-cursor coordination."""
    board_rev: int
    goal: str
    plan: TaskPlan | None
    cursors: dict[str, CursorSnapshot]
    shared_context: dict[str, Any]

    def reset(self, goal: str) -> None: ...
    def apply_plan(self, plan: TaskPlan) -> None: ...
    def apply_patch(self, patch: GraphPatch) -> None: ...
    def ready_tasks(self) -> list[SubTask]: ...
    def claim_task(self, task_id: str, cursor_id: str) -> SubTask | None: ...
    def complete_task(self, task_id: str, summary: str) -> None: ...
    def fail_task(self, task_id: str, reason: str) -> bool: ...  # True if retries remain
    def push_steering(self, instruction: str) -> None: ...
    def drain_steering(self) -> list[str]: ...
    def upsert_cursor(self, snapshot: CursorSnapshot) -> None: ...
    def remove_cursor(self, cursor_id: str) -> None: ...
    def is_finished(self) -> bool: ...
    def snapshot_dict(self) -> dict[str, Any]: ...
```

#### `aether/core/arbiter.py`
```python
class InputArbiter:
    """Time-sliced hardware mouse/keyboard gesture mutex + pause/abort barrier."""
    def lease(self, cursor_id: str, timeout_s: float = 5.0) -> AbstractAsyncContextManager[None]: ...
    def pause(self) -> None: ...
    def resume(self) -> None: ...
    def abort_all(self) -> None: ...
    def reset_abort(self) -> None: ...
    @property
    def is_paused(self) -> bool: ...
    @property
    def is_aborted(self) -> bool: ...
```

#### `aether/core/planner.py` & `aether/core/auditor.py` & `aether/core/worker.py`
- `SwarmPlanner`:
  - `async create_plan(self, goal: str, frame: ScreenFrame, experts: list[ExpertPackInfo]) -> TaskPlan`
  - `async mutate_plan(self, blackboard: LiveBlackboard, frame: ScreenFrame, reason: str, experts: list[ExpertPackInfo]) -> GraphPatch`
- `ContinuousAuditor`:
  - `async check_pre_action(self, action: AtomicAction, task: SubTask, frame: ScreenFrame, experts: list[ExpertPackInfo]) -> AuditVerdict`
  - `async verify_post_action(self, task: SubTask, action: AtomicAction, before_frame: ScreenFrame, after_frame: ScreenFrame, experts: list[ExpertPackInfo], audio_metrics: dict[str, Any] | None = None, audio_bytes: bytes | None = None) -> AuditVerdict`
- `CursorWorker`:
  - `async run_task(self, task: SubTask, cursor: CursorSnapshot, blackboard: LiveBlackboard, experts: list[ExpertPackInfo]) -> tuple[bool, str]`

#### `aether/core/orchestrator.py`
```python
class SwarmOrchestrator:
    """Elastic 1 -> N -> 1 multi-cursor autonomous desktop engine."""
    def __init__(
        self,
        config: AetherConfig,
        event_callback: Callable[[SwarmEvent], None],
        *,
        expert_registry: Any | None = None,
        capturer: Any | None = None,
        input_engine: Any | None = None,
        audio_capturer: Any | None = None,
    ) -> None: ...

    async def start_goal(self, goal: str) -> None: ...
    async def steer(self, instruction: str) -> None: ...
    def pause(self, reason: str = "user") -> None: ...
    def resume(self) -> None: ...
    def emergency_stop(self) -> None: ...
    def resolve_safety_prompt(self, request_id: str, approved: bool) -> None: ...
    def update_config(self, config: AetherConfig) -> None: ...
    def set_speed(
        self,
        effort: ModelEffort | None = None,
        pace: ActionPace | None = None,
    ) -> None: ...
    def get_state_snapshot(self) -> dict[str, Any]: ...
    async def shutdown(self) -> None: ...
```

**SwarmEvent Payload Contracts (emitted via `event_callback`):**
- `"cursor_update"`: `{"cursors": [CursorSnapshot.model_dump(), ...]}`
- `"plan_update"`: `{"plan": TaskPlan.model_dump(), "board_rev": int}`
- `"log"`: `{"level": "info"|"warn"|"error", "source": str, "message": str}`
- `"annotation"`: `AnnotationMark.model_dump()`
- `"safety_prompt"`: `SafetyPromptRequest.model_dump()`
- `"status_change"`: `{"state": "idle"|"planning"|"running"|"paused"|"stopping"|"error", "detail": str}`
- `"error"`: `{"message": str, "recoverable": bool}`
- `"finished"`: `{"goal": str, "success": bool, "summary": str}`

---

### 4.3 `aether/experts/` (`experts-pack`)

#### `aether/experts/registry.py`
```python
class ExpertRegistry:
    """Discovers, matches, and invokes pluggable Expert Packs (manifest + knowledge + tools)."""
    def __init__(
        self,
        experts_dir: Path | None = None,
        disabled_ids: list[str] | None = None,
    ) -> None: ...

    def discover(self) -> list[ExpertPackInfo]: ...
    def list_experts(self) -> list[ExpertPackInfo]: ...
    def get(self, expert_id: str) -> ExpertPackInfo | None: ...
    def set_enabled(self, expert_id: str, enabled: bool) -> None: ...
    def match(
        self,
        goal: str,
        *,
        process_name: str = "",
        window_title: str = "",
    ) -> list[ExpertPackInfo]: ...
    def get_tool(self, tool_name: str) -> Callable[..., Any] | None: ...
    def list_tools(self, expert_ids: list[str] | None = None) -> dict[str, str]: ...
    # Returns {tool_name: concise_signature_and_docstring} for prompt injection
    async def execute_tool(self, tool_name: str, args: dict[str, Any]) -> dict[str, Any]: ...
```

**Expert Pack Convention (`aether/experts/packs/<pack_id>/`):**
- `manifest.json`: fields matching `ExpertPackInfo` (`id`, `name`, `description`, `process_matchers`, `window_matchers`, `prompt_keywords`, `shortcuts`, `auditor_rubric`, `tools_module`).
- `knowledge.md`: compact domain playbook injected into Planner/Worker system context.
- `tools.py` (optional): exports `TOOLS: dict[str, Callable[..., Any]]` (sync or async callables returning `dict[str, Any]`).
- **`fl_studio` pack extras:**
  - `device_AetherBridge.py`: installable FL Studio MIDI Controller Script (`# name=AetherBridge`, atomic IPC dropbox + MIDI doorbell).
  - `aether_apply.pyscript`: installable FL Studio Piano Roll script applying JSON note scores.
  - `tools.py`: zero-token tools (`fl_send_rpc`, `fl_generate_midi_pattern`, `fl_write_pianoroll_score`, `fl_install_scripts`, `fl_check_bridge`).

---

### 4.4 `aether/ui/` (`ui-liquid`)

#### `aether/ui/bridge.py` (Asyncio ↔ Qt6 Thread Bridge)
```python
class SwarmQtBridge(QObject):
    """Owns the background asyncio loop thread and bridges SwarmEvents to Qt signals."""

    cursor_updated = Signal(list)          # list[CursorSnapshot]
    plan_updated = Signal(object, int)     # (TaskPlan, board_rev)
    log_received = Signal(str, str, str)   # (level, source, message)
    annotation_received = Signal(object)   # AnnotationMark
    safety_prompt_received = Signal(object)# SafetyPromptRequest
    status_changed = Signal(str, str)      # (state, detail)
    error_received = Signal(str, bool)     # (message, recoverable)
    swarm_finished = Signal(str, bool, str)# (goal, success, summary)
    raw_event = Signal(object)             # SwarmEvent

    def __init__(self, orchestrator_factory: Callable[[Callable[[SwarmEvent], None]], Any], parent=None) -> None: ...
    def start(self) -> None: ...
    def stop(self) -> None: ...

    # Thread-safe UI -> Orchestrator commands:
    def submit_goal(self, goal: str) -> None: ...
    def submit_steer(self, instruction: str) -> None: ...
    def pause(self, reason: str = "user") -> None: ...
    def resume(self) -> None: ...
    def emergency_stop(self) -> None: ...
    def resolve_safety_prompt(self, request_id: str, approved: bool) -> None: ...
    def update_config(self, config: AetherConfig) -> None: ...
    def set_speed(self, effort: ModelEffort | None = None, pace: ActionPace | None = None) -> None: ...
```

#### `aether/ui/theme.py`, `icons.py`, `physics.py`, `overlay.py`, `dock.py`, `spotlight.py`, `settings_dialog.py`
- `theme.py`: `TOKENS` dict, `make_glass_noise_tile(size: int = 128) -> QPixmap`, `LiquidGlassPanel(QWidget)` (`radius`, `backdrop`, `opacity`, `exclude_from_capture`).
- `icons.py`: `ICONS: dict[str, str]` (inline Lucide SVG paths) + `render_svg_pixmap(name: str, size: int, color: str, dpr: float = 1.0) -> QPixmap`.
- `physics.py`: `CursorVisualState` (Cubic Bézier arc launch + Quintic smootherstep + closed-form critically damped spring settle + velocity tilt + 280ms click ripple).
- `overlay.py`: `MultiCursorOverlayManager(QObject)`:
  - `update_cursors(self, snapshots: list[CursorSnapshot], dock_anchor: tuple[float, float] | None = None) -> None`
  - `add_annotation(self, mark: AnnotationMark) -> None`
  - `clear_annotations(self) -> None`
  - `trigger_kill_flash(self) -> None`
  - `close_all(self) -> None`
- `dock.py`: `FloatingGlassDock(LiquidGlassPanel)`:
  - Signals: `pause_requested()`, `resume_requested()`, `stop_requested()`, `spotlight_requested()`, `settings_requested()`, `speed_changed(object, object)` (`ModelEffort`, `ActionPace`).
  - Methods: `set_cursors(list[CursorSnapshot])`, `set_status(state: str, detail: str)`, `get_slot_anchor(slot: int) -> tuple[float, float]`, `pulse_kill() -> None`.
- `spotlight.py`: `SpotlightCommandBar(LiquidGlassPanel)`:
  - Signals: `goal_submitted(str)`, `steer_submitted(str)`, `safety_decided(str, bool)`.
  - Methods: `toggle()`, `summon()`, `dismiss()`, `set_plan(plan: TaskPlan)`, `set_status(state: str, detail: str)`, `show_safety_prompt(req: SafetyPromptRequest)`, `append_log(level: str, source: str, msg: str)`.
- `settings_dialog.py`: `SettingsDialog(LiquidGlassPanel)`:
  - Signals: `config_saved(object)` (`AetherConfig`).
  - Methods: `load_from_config(cfg: AetherConfig, experts: list[ExpertPackInfo]) -> None`.

---

## 5. Verification & Integration Checklist

1. **Zero-Key First Boot:** If `config.has_api_keys()` is `False`, `app.py` still boots cleanly into the liquid-glass dock and prompts the user in Spotlight/Settings to add 1–5 free Google AI Studio keys (with direct instructions to create keys in separate GCP projects).
2. **Double-Esc Safety Invariant:** `SafetyHooks` fires `on_kill` -> `bridge.emergency_stop()` -> `input_engine.release_all_modifiers()` + `arbiter.abort_all()` + `dock.pulse_kill()` + `overlay.trigger_kill_flash()`.
3. **Zero Self-Capture Invariant:** All overlay, dock, and spotlight windows invoke `set_capture_excluded(hwnd, True)` (`WDA_EXCLUDEFROMCAPTURE = 0x11`) so Gemini never sees Aether's own cursors or glass chrome.
4. **Headless Linux Testability:** `aether.models`, `aether.config`, `aether.core`, `aether.experts`, and `aether.platform` (in fallback mode) import and unit-test cleanly without Windows DLLs or real API calls.
