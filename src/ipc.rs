//! Local Loopback HTTP/1.1 IPC Server, Streamable HTTP MCP Endpoint, and Higgsfield Swarm Executor.
//!
//! Strictly binds to `127.0.0.1:47821` (loopback only — zero external network exposure) and serves:
//! - `GET  /health` -> `200 OK` JSON [`DaemonStatus`]
//! - `POST /rpc`    -> Executes [`IpcCommand`] (or [`IpcRequestEnvelope`], plus `stop`, `test_burst`, `toggle_popover`)
//! - `POST /mcp`    -> Full Streamable HTTP MCP endpoint delegating directly into [`crate::mcp::handle_jsonrpc_message`]
//!
//! Also provides [`SwarmExecutor`] (1..=8 concurrent Liquid Glass cursor lanes with `<5ms` micro-sliced
//! physical `SendInput` arbitration and parallel non-GUI `FlBeat`/`FlMidi`/`Wait` lanes) and
//! [`ipc_client_call`] + [`ensure_daemon_running`] for `Aether.exe --mcp` auto-waking the GUI daemon.

use std::collections::VecDeque;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;

use crate::config::ConfigStore;
use crate::fl_studio::FlStudioEngine;
use crate::instant::{try_route_instant_with_windows, InstantRoute};
use crate::mcp::McpBackend;
use crate::memory::SessionMemory;
use crate::physics::SharedPhysics;
use crate::platform::{
    DesktopObserver, GlassEngineHandle, KillSwitch, MouseButton, PhysicalInputArbiter,
    WindowController,
};
use crate::protocol::{
    norm_to_px, CursorLane, CursorRole, CursorState, DaemonStatus, FlBeatRequest, FlBeatResult,
    FocusOrOpenRequest, IpcCommand, IpcRequestEnvelope, IpcResponse, IpcResponseEnvelope,
    LaneRunResult, ObserveRequest, OperatingMode, PaceMode, PromptRouteKind, PromptSubmitRequest,
    PromptSubmitResult, SwarmAction, SwarmRunRequest, SwarmRunResult, UiElement, VoiceState,
    WindowInfo, AETHER_VERSION, MAX_CURSORS,
};
use crate::voice::VoiceEngine;

/// Default loopback-only IPC & Streamable HTTP MCP address (`127.0.0.1:47821`).
pub const LOCAL_IPC_ADDR: &str = "127.0.0.1:47821";

/// Maximum concurrent cursor lanes accepted in a single swarm wave (`1..=8`).
pub const MAX_SWARM_LANES: usize = 8;

/// Maximum queued Live Voice / Quick Task prompts retained for Antigravity MCP pickup.
const MAX_PENDING_PROMPTS: usize = 32;

/// Maximum age of cached UIA elements before `handle_submit_prompt` refreshes live controls.
const UIA_CACHE_MAX_AGE: Duration = Duration::from_millis(750);

/// Maximum normalized-grid radius for `Burst` zero-mouse-steal UIA `TypeText` hit-testing.
const UIA_TYPE_HIT_TEST_RADIUS_NORM: i32 = 32;

/// Maximum allowed HTTP header block size (64 KiB).
const MAX_HTTP_HEADER_BYTES: usize = 64 * 1024;

/// Maximum allowed HTTP request body size (16 MiB — accommodates rich MCP payloads).
const MAX_HTTP_BODY_BYTES: usize = 16 * 1024 * 1024;

/// Resolve the active loopback IPC bind/connect address, honoring `AETHER_IPC_ADDR` only when loopback.
pub fn ipc_addr() -> String {
    if let Ok(raw) = std::env::var("AETHER_IPC_ADDR") {
        let trimmed = raw.trim();
        if let Ok(sock) = trimmed.parse::<SocketAddr>() {
            if sock.ip().is_loopback() {
                return sock.to_string();
            }
            tracing::warn!(
                "Ignoring non-loopback AETHER_IPC_ADDR={trimmed}; enforcing loopback {LOCAL_IPC_ADDR}"
            );
        } else if trimmed.starts_with("127.0.0.1:") || trimmed.starts_with("localhost:") {
            return trimmed.to_string();
        }
    }
    LOCAL_IPC_ADDR.to_string()
}

/// Shared runtime state owned by the live Aether GUI Daemon.
pub struct AppState {
    pub started_at: Instant,
    pub ipc_addr: String,
    pub config: ConfigStore,
    pub voice: VoiceEngine,
    pub pending_prompts: Arc<Mutex<VecDeque<PromptSubmitRequest>>>,
    pub cached_uia: Arc<Mutex<Vec<UiElement>>>,
    pub cached_uia_meta: Arc<Mutex<Option<(Instant, u64)>>>,
    pub shimmer_gen: Arc<AtomicU64>,
    pub physics: SharedPhysics,
    pub memory: SessionMemory,
    pub kill_switch: Arc<KillSwitch>,
    pub arbiter: PhysicalInputArbiter,
    pub observer: DesktopObserver,
    pub glass: GlassEngineHandle,
    pub fl: FlStudioEngine,
    pub shutdown_tx: watch::Sender<bool>,
}

impl AppState {
    /// Build a live [`DaemonStatus`] telemetry snapshot for `GET /health` and `aether_status`.
    pub fn daemon_status(&self) -> DaemonStatus {
        let (active_cursors, has_active_motion, mode, pace, cursors) = {
            let eng = self.physics.lock().unwrap_or_else(|e| e.into_inner());
            (
                eng.active_cursor_count(),
                eng.has_active_motion(),
                eng.mode(),
                eng.pace(),
                eng.snapshot_cursors(),
            )
        };
        let fl_status = self.fl.get_status();
        self.memory.sync_fl_status(&fl_status);

        DaemonStatus {
            version: AETHER_VERSION.to_string(),
            pid: std::process::id(),
            uptime_secs: self.started_at.elapsed().as_secs(),
            overlay_visible: self.glass.is_overlay_visible(),
            dock_visible: self.glass.is_dock_visible(),
            active_cursors,
            has_active_motion,
            mode,
            pace,
            kill_switch_count: self.kill_switch.trigger_count(),
            kill_switch_tripped: self.kill_switch.is_tripped(),
            cursors,
            fl_bridge_connected: fl_status.bridge_active || self.fl.is_bridge_connected(),
            fl_midi_port: self.fl.midi_port_name(),
            fl_status: Some(fl_status),
            ipc_endpoint: format!("http://{}", self.ipc_addr),
        }
    }

    /// Queue a Live Voice / Quick Task request for Antigravity MCP pickup and return its ID.
    pub fn enqueue_pending_prompt(&self, req: PromptSubmitRequest) -> String {
        let mut queue = self
            .pending_prompts
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if queue.len() >= MAX_PENDING_PROMPTS {
            queue.pop_front();
        }
        queue.push_back(req);
        format!("prompt-{}", uuid::Uuid::new_v4().simple())
    }

    /// Non-destructively snapshot queued Live Voice / Quick Task prompts.
    pub fn peek_pending_prompts(&self) -> Vec<PromptSubmitRequest> {
        self.pending_prompts
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .cloned()
            .collect()
    }

    /// Drain all queued Live Voice / Quick Task prompts.
    pub fn drain_pending_prompts(&self) -> Vec<PromptSubmitRequest> {
        self.pending_prompts
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .drain(..)
            .collect()
    }

    /// Replace the cached UIA element list from the latest `ObserveResult` or live refresh.
    pub fn update_cached_uia(&self, elements: Vec<UiElement>) {
        self.update_cached_uia_for_hwnd(elements, 0);
    }

    /// Replace the cached UIA element list along with its foreground `HWND` stamp.
    pub fn update_cached_uia_for_hwnd(&self, elements: Vec<UiElement>, fg_hwnd: u64) {
        {
            let mut guard = self.cached_uia.lock().unwrap_or_else(|e| e.into_inner());
            *guard = elements;
        }
        let mut meta = self
            .cached_uia_meta
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        *meta = Some((Instant::now(), fg_hwnd));
    }

    /// Clone the most recently observed UIA elements.
    pub fn snapshot_cached_uia(&self) -> Vec<UiElement> {
        self.cached_uia
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    fn uia_needs_refresh(&self, fg_hwnd: u64) -> bool {
        let empty = self
            .cached_uia
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_empty();
        if empty {
            return true;
        }
        let meta = self
            .cached_uia_meta
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        match *meta {
            Some((ts, prev_hwnd)) => {
                ts.elapsed() > UIA_CACHE_MAX_AGE
                    || (fg_hwnd != 0 && prev_hwnd != 0 && prev_hwnd != fg_hwnd)
            }
            None => true,
        }
    }

    /// Return fresh cached UIA elements, refreshing via `observer.inspect_uia(160)` if empty,
    /// older than `750ms`, or when the foreground window `HWND` changed.
    pub fn fresh_uia_for_hwnd(&self, fg_hwnd: u64) -> Vec<UiElement> {
        if self.uia_needs_refresh(fg_hwnd) {
            let fresh = self.observer.inspect_uia(160);
            self.update_cached_uia_for_hwnd(fresh.clone(), fg_hwnd);
            fresh
        } else {
            self.snapshot_cached_uia()
        }
    }

    /// Offload window enumeration and any UIA cache refresh onto Tokio's blocking pool.
    pub async fn fresh_windows_and_uia(&self) -> (Vec<WindowInfo>, Vec<UiElement>) {
        let obs = self.observer.clone();
        let open_windows = tokio::task::spawn_blocking(move || obs.enumerate_windows())
            .await
            .unwrap_or_default();
        let fg_hwnd = open_windows
            .iter()
            .find(|w| w.is_foreground)
            .map(|w| w.hwnd)
            .unwrap_or(0);
        let elements = if self.uia_needs_refresh(fg_hwnd) {
            let obs = self.observer.clone();
            let fresh = tokio::task::spawn_blocking(move || obs.inspect_uia(160))
                .await
                .unwrap_or_default();
            self.update_cached_uia_for_hwnd(fresh.clone(), fg_hwnd);
            fresh
        } else {
            self.snapshot_cached_uia()
        };
        (open_windows, elements)
    }

    /// Enable the glass thinking shimmer, returning the monotonic generation token for auto-timeout.
    pub fn enable_thinking_shimmer(&self) -> u64 {
        let gen = self.shimmer_gen.fetch_add(1, Ordering::AcqRel) + 1;
        {
            let mut eng = self.physics.lock().unwrap_or_else(|e| e.into_inner());
            eng.set_thinking_shimmer(true);
        }
        self.glass.wake();
        gen
    }

    /// Clear the glass thinking shimmer and invalidate any pending timeout generation.
    pub fn clear_thinking_shimmer(&self) {
        self.shimmer_gen.fetch_add(1, Ordering::AcqRel);
        {
            let mut eng = self.physics.lock().unwrap_or_else(|e| e.into_inner());
            eng.set_thinking_shimmer(false);
        }
        self.glass.wake();
    }

    /// Execute an immediate `<1ms` emergency stop: trip kill switch, release held input modifiers,
    /// clear thinking shimmer & voice RMS, snap all cursors back to the right-side dock, and hide overlay.
    pub fn emergency_stop(&self, reason: &str) {
        self.kill_switch.trip();
        self.arbiter.release_all_modifiers_sync();
        self.shimmer_gen.fetch_add(1, Ordering::AcqRel);
        {
            let mut eng = self.physics.lock().unwrap_or_else(|e| e.into_inner());
            eng.set_listening_rms(0.0);
            eng.set_thinking_shimmer(false);
            eng.recall_all_to_dock();
        }
        self.glass.hide_overlay_now();
        self.glass.wake();
        self.memory
            .record_action(format!("stop ({reason})"), true);
    }

    /// Signal the daemon shutdown channel and stop voice, hooks, and the native Win32 glass/dock loop.
    pub fn request_shutdown(&self) {
        self.voice.shutdown();
        let _ = self.shutdown_tx.send(true);
        self.kill_switch.shutdown();
        self.glass.shutdown();
    }
}

/// Direct in-process [`McpBackend`] implementation for `POST http://127.0.0.1:47821/mcp`.
impl McpBackend for AppState {
    async fn execute_ipc(&self, cmd: IpcCommand) -> Result<IpcResponse, String> {
        Ok(dispatch_ipc_command(self, cmd).await)
    }

    async fn peek_pending_prompts(&self) -> Vec<PromptSubmitRequest> {
        self.peek_pending_prompts()
    }

    async fn take_pending_prompts(&self) -> Vec<PromptSubmitRequest> {
        self.drain_pending_prompts()
    }
}

// ---------------------------------------------------------------------------
// High-Speed Higgsfield Swarm Executor (1..=8 Simultaneous Cursor Lanes)
// ---------------------------------------------------------------------------

/// Executes `1..=8` simultaneous [`CursorLane`]s out of Aether's right-side Liquid Glass dock.
///
/// - Launches **only** the cursors requested in the wave.
/// - Runs non-GUI lanes (`FlMidi`, `FlBeat`, `Wait`) truly in parallel via `tokio::spawn`.
/// - Micro-slices physical GUI `SendInput` actions across [`PhysicalInputArbiter`]'s async mutex
///   so 5+ cursors fly visually at 120fps Higgsfield speed with zero focus/coordinate collisions.
/// - Aborts immediately if `Esc × 2` (`kill_switch.is_tripped()`) or `aether_stop` fires.
pub struct SwarmExecutor;

struct ActiveAgentsGuard<'a>(&'a KillSwitch);

impl<'a> ActiveAgentsGuard<'a> {
    fn acquire(ks: &'a KillSwitch) -> Self {
        ks.set_agents_active(true);
        Self(ks)
    }
}

impl Drop for ActiveAgentsGuard<'_> {
    fn drop(&mut self) {
        self.0.set_agents_active(false);
    }
}

impl SwarmExecutor {
    /// Execute a full [`SwarmRunRequest`] wave and return its structured [`SwarmRunResult`].
    pub async fn execute(state: &AppState, req: SwarmRunRequest) -> SwarmRunResult {
        let started = Instant::now();
        state.kill_switch.reset_for_run();
        let _active_guard = ActiveAgentsGuard::acquire(&state.kill_switch);

        let effective_mode = req.mode.unwrap_or_else(|| state.config.mode());
        let effective_pace = req.pace.unwrap_or_else(|| state.config.pace());
        let lanes: Vec<CursorLane> = req.resolved_lanes_for_mode_with_default(effective_mode);

        // Sync screen metrics, operating mode, pace override, and staged Coach annotations.
        let (screen_w, screen_h, _dpi) = state.arbiter.screen_metrics();
        state.shimmer_gen.fetch_add(1, Ordering::AcqRel);
        {
            let mut eng = state.physics.lock().unwrap_or_else(|e| e.into_inner());
            eng.set_screen_size(screen_w, screen_h);
            eng.set_thinking_shimmer(false);
            eng.set_mode(effective_mode);
            eng.set_pace(effective_pace);
            for mark in &req.annotations {
                eng.add_annotation(mark.clone());
            }
        }
        state.glass.wake();

        if lanes.is_empty() {
            let res = SwarmRunResult {
                ok: true,
                pace: effective_pace,
                lanes_used: 0,
                total_actions_executed: 0,
                elapsed_ms: started.elapsed().as_millis() as u64,
                killed_by_user: false,
                lane_results: Vec::new(),
                fl_beat_results: Vec::new(),
                error: None,
            };
            state.memory.record_swarm_run(&req, &res);
            return res;
        }

        let lanes_used = lanes.len();
        let pace = effective_pace;
        let cached_uia = state.snapshot_cached_uia();
        let allow_uia_fast_path = effective_mode == OperatingMode::Burst;
        let mut handles = Vec::with_capacity(lanes_used);

        for (lane_idx, lane) in lanes.into_iter().enumerate() {
            let physics = Arc::clone(&state.physics);
            let memory = state.memory.clone();
            let kill_switch = Arc::clone(&state.kill_switch);
            let arbiter = state.arbiter.clone();
            let observer = state.observer.clone();
            let glass = state.glass.clone();
            let fl = state.fl.clone();
            let lane_uia = cached_uia.clone();

            handles.push(tokio::spawn(async move {
                execute_single_lane(
                    lane_idx,
                    lane,
                    effective_mode,
                    pace,
                    allow_uia_fast_path,
                    lane_uia,
                    screen_w,
                    screen_h,
                    physics,
                    memory,
                    kill_switch,
                    arbiter,
                    observer,
                    glass,
                    fl,
                )
                .await
            }));
        }

        let mut lane_results = Vec::with_capacity(lanes_used);
        let mut fl_beat_results = Vec::new();
        let mut total_actions_executed = 0usize;
        let mut killed_by_user = false;
        let mut all_ok = true;
        let mut first_error: Option<String> = None;

        for handle in handles {
            match handle.await {
                Ok((lane_res, lane_beats, lane_killed)) => {
                    total_actions_executed += lane_res.actions_completed;
                    if lane_killed {
                        killed_by_user = true;
                    }
                    if !lane_res.ok {
                        all_ok = false;
                        if first_error.is_none() {
                            first_error = lane_res.error.clone();
                        }
                    }
                    fl_beat_results.extend(lane_beats);
                    lane_results.push(lane_res);
                }
                Err(join_err) => {
                    all_ok = false;
                    if first_error.is_none() {
                        first_error = Some(format!("Cursor lane task panicked: {join_err}"));
                    }
                }
            }
        }

        if state.kill_switch.is_tripped() {
            killed_by_user = true;
        }

        if killed_by_user {
            state.arbiter.release_all_modifiers_sync();
            {
                let mut eng = state.physics.lock().unwrap_or_else(|e| e.into_inner());
                eng.recall_all_to_dock();
            }
            state.glass.wake();
            all_ok = false;
            if first_error.is_none() {
                first_error = Some("Aborted immediately by Esc × 2 / aether_stop".to_string());
            }
        } else if req.return_to_dock {
            {
                let mut eng = state.physics.lock().unwrap_or_else(|e| e.into_inner());
                eng.recall_all_to_dock();
            }
            state.glass.wake();
        }

        let result = SwarmRunResult {
            ok: all_ok && !killed_by_user,
            pace,
            lanes_used,
            total_actions_executed,
            elapsed_ms: started.elapsed().as_millis() as u64,
            killed_by_user,
            lane_results,
            fl_beat_results,
            error: first_error,
        };

        state.memory.record_swarm_run(&req, &result);
        result
    }

    /// Graceful legacy no-op for `test_burst` IPC callers (v4.0 removed the dock `Test Burst` button).
    pub async fn run_test_burst(state: &AppState) -> SwarmRunResult {
        SwarmRunResult {
            ok: true,
            pace: state.physics.lock().unwrap_or_else(|e| e.into_inner()).pace(),
            lanes_used: 0,
            total_actions_executed: 0,
            elapsed_ms: 0,
            killed_by_user: false,
            lane_results: Vec::new(),
            fl_beat_results: Vec::new(),
            error: None,
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn execute_single_lane(
    lane_idx: usize,
    lane: CursorLane,
    effective_mode: OperatingMode,
    pace: PaceMode,
    allow_uia_fast_path: bool,
    cached_uia: Vec<UiElement>,
    screen_w: u32,
    screen_h: u32,
    physics: SharedPhysics,
    memory: SessionMemory,
    kill_switch: Arc<KillSwitch>,
    arbiter: PhysicalInputArbiter,
    observer: DesktopObserver,
    glass: GlassEngineHandle,
    fl: FlStudioEngine,
) -> (LaneRunResult, Vec<FlBeatResult>, bool) {
    let reported_slot = lane.slot.unwrap_or(lane_idx);
    let visual_slot = if effective_mode == OperatingMode::Skydive {
        0
    } else {
        reported_slot % MAX_CURSORS
    };
    let role = lane.role;
    let name = lane
        .name
        .clone()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| role.default_name(reported_slot));
    let color_hex = lane.color_hex.clone();

    let actions_total = lane.actions.len();
    let mut actions_completed = 0usize;
    let mut logs = Vec::with_capacity(actions_total);
    let mut fl_beats = Vec::new();
    let mut launched = false;
    let mut killed = false;
    let mut lane_error: Option<String> = None;

    for action in &lane.actions {
        if kill_switch.is_tripped() {
            killed = true;
            break;
        }
        if kill_switch.is_user_yielded() {
            set_visual_state(
                &physics,
                &glass,
                visual_slot,
                CursorState::Paused,
                "Yielding to mouse",
            );
            if sleep_with_kill_check(450, &kill_switch).await {
                killed = true;
                break;
            }
            kill_switch.clear_user_yield();
        }

        let caption = action.short_label();
        let step_result: Result<String, String> = match action {
            SwarmAction::Move { x, y, raw_px, .. } => {
                let (px, py) = resolve_coords(*x, *y, *raw_px, screen_w, screen_h);
                if animate_cursor_to(
                    &physics,
                    &glass,
                    &kill_switch,
                    visual_slot,
                    &mut launched,
                    px,
                    py,
                    role,
                    &name,
                    color_hex.as_deref(),
                    &caption,
                    pace,
                )
                .await
                {
                    killed = true;
                    break;
                }
                arbiter
                    .move_mouse_px(px, py)
                    .await
                    .map(|_| format!("move ({px:.0},{py:.0})"))
            }

            SwarmAction::Click { x, y, raw_px, .. } => {
                let (px, py) = resolve_coords(*x, *y, *raw_px, screen_w, screen_h);
                if animate_cursor_to(
                    &physics,
                    &glass,
                    &kill_switch,
                    visual_slot,
                    &mut launched,
                    px,
                    py,
                    role,
                    &name,
                    color_hex.as_deref(),
                    &caption,
                    pace,
                )
                .await
                {
                    killed = true;
                    break;
                }
                trigger_visual_click(&physics, &glass, visual_slot, Some((px, py)), &caption);
                if allow_uia_fast_path && !*raw_px {
                    let nx = x.clamp(0.0, 999.0).round() as u16;
                    let ny = y.clamp(0.0, 999.0).round() as u16;
                    let obs_u = observer.clone();
                    let invoked = tokio::task::spawn_blocking(move || obs_u.try_uia_invoke_at_norm(nx, ny))
                        .await
                        .ok()
                        .and_then(Result::ok)
                        .unwrap_or(false);
                    if invoked {
                        actions_completed += 1;
                        logs.push(format!("uia_invoke ({nx},{ny})"));
                        let delay_ms = pace.inter_action_delay_ms();
                        if delay_ms > 0 && actions_completed < actions_total {
                            if sleep_with_kill_check(delay_ms, &kill_switch).await {
                                killed = true;
                                break;
                            }
                        }
                        continue;
                    }
                }
                arbiter
                    .click_px(px, py, MouseButton::Left, pace.click_hold_ms())
                    .await
                    .map(|_| format!("click ({px:.0},{py:.0})"))
            }

            SwarmAction::DoubleClick { x, y, raw_px, .. } => {
                let (px, py) = resolve_coords(*x, *y, *raw_px, screen_w, screen_h);
                if animate_cursor_to(
                    &physics,
                    &glass,
                    &kill_switch,
                    visual_slot,
                    &mut launched,
                    px,
                    py,
                    role,
                    &name,
                    color_hex.as_deref(),
                    &caption,
                    pace,
                )
                .await
                {
                    killed = true;
                    break;
                }
                trigger_visual_click(&physics, &glass, visual_slot, Some((px, py)), &caption);
                arbiter
                    .double_click_px(px, py, pace.click_hold_ms())
                    .await
                    .map(|_| format!("double_click ({px:.0},{py:.0})"))
            }

            SwarmAction::RightClick { x, y, raw_px, .. } => {
                let (px, py) = resolve_coords(*x, *y, *raw_px, screen_w, screen_h);
                if animate_cursor_to(
                    &physics,
                    &glass,
                    &kill_switch,
                    visual_slot,
                    &mut launched,
                    px,
                    py,
                    role,
                    &name,
                    color_hex.as_deref(),
                    &caption,
                    pace,
                )
                .await
                {
                    killed = true;
                    break;
                }
                trigger_visual_click(&physics, &glass, visual_slot, Some((px, py)), &caption);
                arbiter
                    .click_px(px, py, MouseButton::Right, pace.click_hold_ms())
                    .await
                    .map(|_| format!("right_click ({px:.0},{py:.0})"))
            }

            SwarmAction::Drag {
                from_x,
                from_y,
                to_x,
                to_y,
                duration_ms,
                raw_px,
                ..
            } => {
                let (sx, sy) = resolve_coords(*from_x, *from_y, *raw_px, screen_w, screen_h);
                let (ex, ey) = resolve_coords(*to_x, *to_y, *raw_px, screen_w, screen_h);
                if animate_cursor_to(
                    &physics,
                    &glass,
                    &kill_switch,
                    visual_slot,
                    &mut launched,
                    sx,
                    sy,
                    role,
                    &name,
                    color_hex.as_deref(),
                    &caption,
                    pace,
                )
                .await
                {
                    killed = true;
                    break;
                }
                trigger_visual_click(&physics, &glass, visual_slot, Some((sx, sy)), &caption);
                {
                    let mut eng = physics.lock().unwrap_or_else(|e| e.into_inner());
                    eng.move_cursor_to(visual_slot, ex, ey, Some(&caption));
                }
                glass.wake();
                let dur = duration_ms.unwrap_or(match pace {
                    PaceMode::Insane => 80,
                    PaceMode::Fast => 140,
                    PaceMode::Smooth => 260,
                });
                arbiter
                    .drag_px(sx, sy, ex, ey, dur)
                    .await
                    .map(|_| format!("drag ({sx:.0},{sy:.0})->({ex:.0},{ey:.0})"))
            }

            SwarmAction::TypeText {
                text,
                x,
                y,
                press_enter,
                clear_first,
                raw_px,
                ..
            } => {
                if let (Some(tx), Some(ty)) = (x, y) {
                    let (px, py) = resolve_coords(*tx, *ty, *raw_px, screen_w, screen_h);
                    if animate_cursor_to(
                        &physics,
                        &glass,
                        &kill_switch,
                        visual_slot,
                        &mut launched,
                        px,
                        py,
                        role,
                        &name,
                        color_hex.as_deref(),
                        &caption,
                        pace,
                    )
                    .await
                    {
                        killed = true;
                        break;
                    }
                    trigger_visual_click(&physics, &glass, visual_slot, Some((px, py)), &caption);
                    if allow_uia_fast_path && !*raw_px && !*press_enter && !*clear_first {
                        let nx = tx.clamp(0.0, 999.0).round() as u16;
                        let ny = ty.clamp(0.0, 999.0).round() as u16;
                        if let Some(el_id) = find_cached_editable_element(&cached_uia, nx, ny) {
                            let obs_u = observer.clone();
                            let text_own = text.clone();
                            let updated = tokio::task::spawn_blocking(move || {
                                obs_u.try_uia_set_value(el_id, &text_own)
                            })
                            .await
                            .ok()
                            .and_then(Result::ok)
                            .unwrap_or(false);
                            if updated {
                                actions_completed += 1;
                                logs.push(format!(
                                    "uia_set_value id={el_id} ({} chars)",
                                    text.chars().count()
                                ));
                                let delay_ms = pace.inter_action_delay_ms();
                                if delay_ms > 0 && actions_completed < actions_total {
                                    if sleep_with_kill_check(delay_ms, &kill_switch).await {
                                        killed = true;
                                        break;
                                    }
                                }
                                continue;
                            }
                        }
                    }
                    if let Err(e) = arbiter
                        .click_px(px, py, MouseButton::Left, pace.click_hold_ms())
                        .await
                    {
                        lane_error = Some(e);
                        break;
                    }
                } else if launched {
                    set_visual_state(&physics, &glass, visual_slot, CursorState::Acting, &caption);
                }
                arbiter
                    .type_text_unicode(text, *clear_first, *press_enter)
                    .await
                    .map(|_| format!("type_text ({} chars)", text.chars().count()))
            }

            SwarmAction::Hotkey { keys, .. } => {
                if launched {
                    set_visual_state(&physics, &glass, visual_slot, CursorState::Acting, &caption);
                }
                arbiter
                    .hotkey(keys)
                    .await
                    .map(|_| format!("hotkey {}", keys.join("+")))
            }

            SwarmAction::KeyPress { key, repeat, .. } => {
                if launched {
                    set_visual_state(&physics, &glass, visual_slot, CursorState::Acting, &caption);
                }
                arbiter
                    .key_press(key, (*repeat).max(1))
                    .await
                    .map(|_| format!("key_press {key}x{}", (*repeat).max(1)))
            }

            SwarmAction::Scroll {
                x,
                y,
                delta_y,
                delta_x,
                raw_px,
                ..
            } => {
                let target_px = match (x, y) {
                    (Some(sx), Some(sy)) => {
                        let (px, py) = resolve_coords(*sx, *sy, *raw_px, screen_w, screen_h);
                        if animate_cursor_to(
                            &physics,
                            &glass,
                            &kill_switch,
                            visual_slot,
                            &mut launched,
                            px,
                            py,
                            role,
                            &name,
                            color_hex.as_deref(),
                            &caption,
                            pace,
                        )
                        .await
                        {
                            killed = true;
                            break;
                        }
                        Some((px, py))
                    }
                    _ => None,
                };
                arbiter
                    .scroll_px(target_px, *delta_y, *delta_x)
                    .await
                    .map(|_| format!("scroll dy={delta_y} dx={delta_x}"))
            }

            // Non-GUI parallel action: Wait (no PhysicalInputArbiter lock!)
            SwarmAction::Wait { duration_ms, .. } => {
                if launched {
                    set_visual_state(&physics, &glass, visual_slot, CursorState::Waiting, &caption);
                }
                if sleep_with_kill_check(*duration_ms, &kill_switch).await {
                    killed = true;
                    break;
                }
                Ok(format!("wait {duration_ms}ms"))
            }

            // Smart single-window reuse
            SwarmAction::FocusOrOpen {
                app,
                title_hint,
                url,
                args,
                launch_if_missing,
            } => {
                let f_req = FocusOrOpenRequest {
                    app: app.clone(),
                    title_hint: title_hint.clone(),
                    url: url.clone(),
                    args: args.clone(),
                    launch_if_missing: *launch_if_missing,
                };
                if launched {
                    set_visual_state(&physics, &glass, visual_slot, CursorState::Acting, &caption);
                }
                match WindowController::focus_or_open(&f_req, &memory, &observer, &arbiter).await {
                    Ok(res) if res.ok => Ok(format!(
                        "focus_or_open {} (reused={}, spawned={})",
                        f_req.app, res.reused_existing, res.spawned_new
                    )),
                    Ok(res) => Err(res
                        .error
                        .unwrap_or_else(|| format!("focus_or_open failed for '{}'", f_req.app))),
                    Err(e) => Err(e),
                }
            }

            // Non-GUI parallel action: FL Studio AetherBridge RPC / MIDI CC (no GUI lock!)
            SwarmAction::FlMidi {
                command,
                params,
                cc,
                value,
                channel,
            } => {
                if launched {
                    set_visual_state(&physics, &glass, visual_slot, CursorState::Acting, &caption);
                }
                fl.send_command(command, params.clone(), *cc, *value, *channel)
                    .await
                    .map(|_| format!("fl_midi {command}"))
            }

            // Non-GUI parallel action: Pure-Rust FL Studio beat/MIDI generator (no GUI lock!)
            SwarmAction::FlBeat {
                genre,
                root_key,
                scale,
                bpm,
                bars,
                stem,
                pattern,
                pattern_name,
                seed,
                apply_rpc,
            } => {
                if launched {
                    set_visual_state(&physics, &glass, visual_slot, CursorState::Acting, &caption);
                }
                let beat_req = FlBeatRequest {
                    genre: genre.clone(),
                    root_key: root_key.clone(),
                    scale: scale.clone(),
                    bpm: *bpm,
                    bars: *bars,
                    stem: stem.clone(),
                    pattern: *pattern,
                    pattern_name: pattern_name.clone(),
                    seed: *seed,
                    clear_existing: true,
                    apply_rpc: *apply_rpc,
                };
                match fl.generate_beat(&beat_req, &memory).await {
                    Ok(res) => {
                        let summary = format!(
                            "fl_beat {} {} {} ({} notes @ {:.0} BPM)",
                            res.genre, res.root_key, res.scale, res.note_count, res.bpm
                        );
                        let ok = res.ok;
                        let err_msg = res.error.clone();
                        fl_beats.push(res);
                        if ok {
                            Ok(summary)
                        } else {
                            Err(err_msg.unwrap_or_else(|| "fl_beat returned ok=false".to_string()))
                        }
                    }
                    Err(e) => Err(e),
                }
            }
        };

        match step_result {
            Ok(log_line) => {
                actions_completed += 1;
                logs.push(log_line);
            }
            Err(err) => {
                if kill_switch.is_tripped() {
                    killed = true;
                } else {
                    lane_error = Some(err);
                }
                break;
            }
        }

        let delay_ms = pace.inter_action_delay_ms();
        if delay_ms > 0 && actions_completed < actions_total {
            if sleep_with_kill_check(delay_ms, &kill_switch).await {
                killed = true;
                break;
            }
        }
    }

    let ok = lane_error.is_none() && !killed;
    let lane_res = LaneRunResult {
        slot: reported_slot,
        name,
        role,
        actions_completed,
        actions_total,
        ok,
        logs,
        error: lane_error,
    };
    (lane_res, fl_beats, killed)
}

fn find_cached_editable_element(elements: &[UiElement], norm_x: u16, norm_y: u16) -> Option<usize> {
    let nx = norm_x as i32;
    let ny = norm_y as i32;
    let radius_sq = UIA_TYPE_HIT_TEST_RADIUS_NORM * UIA_TYPE_HIT_TEST_RADIUS_NORM;
    elements
        .iter()
        .filter(|el| {
            el.is_enabled
                && matches!(
                    el.control_type.as_str(),
                    "Edit" | "ComboBox" | "Document"
                )
        })
        .filter_map(|el| {
            let dx = el.norm_x as i32 - nx;
            let dy = el.norm_y as i32 - ny;
            let dist_sq = dx * dx + dy * dy;
            if dist_sq <= radius_sq {
                Some((dist_sq, el.id))
            } else {
                None
            }
        })
        .min_by_key(|(d, _)| *d)
        .map(|(_, id)| id)
}

#[inline]
fn resolve_coords(x: f32, y: f32, raw_px: bool, screen_w: u32, screen_h: u32) -> (f32, f32) {
    if raw_px {
        (x, y)
    } else {
        norm_to_px(x, y, screen_w, screen_h)
    }
}

#[allow(clippy::too_many_arguments)]
async fn animate_cursor_to(
    physics: &SharedPhysics,
    glass: &GlassEngineHandle,
    kill_switch: &KillSwitch,
    visual_slot: usize,
    launched: &mut bool,
    px: f32,
    py: f32,
    role: CursorRole,
    name: &str,
    color_hex: Option<&str>,
    caption: &str,
    pace: PaceMode,
) -> bool {
    let settle_ms = if !*launched {
        let wait_ms = {
            let mut eng = physics.lock().unwrap_or_else(|e| e.into_inner());
            eng.launch_cursor(
                visual_slot,
                px,
                py,
                role,
                Some(name),
                color_hex,
                Some(caption),
            );
            eng.recommended_launch_wait_ms(visual_slot)
        };
        *launched = true;
        glass.wake();
        wait_ms
    } else {
        {
            let mut eng = physics.lock().unwrap_or_else(|e| e.into_inner());
            eng.move_cursor_arc_to(visual_slot, px, py, Some(caption))
        }
    };

    let _ = pace;
    glass.wake();
    if settle_ms > 0 {
        sleep_with_kill_check(settle_ms, kill_switch).await
    } else {
        kill_switch.is_tripped()
    }
}

fn trigger_visual_click(
    physics: &SharedPhysics,
    glass: &GlassEngineHandle,
    visual_slot: usize,
    at: Option<(f32, f32)>,
    caption: &str,
) {
    {
        let mut eng = physics.lock().unwrap_or_else(|e| e.into_inner());
        eng.trigger_click(visual_slot, at, Some(caption));
    }
    glass.wake();
}

fn set_visual_state(
    physics: &SharedPhysics,
    glass: &GlassEngineHandle,
    visual_slot: usize,
    state: CursorState,
    caption: &str,
) {
    {
        let mut eng = physics.lock().unwrap_or_else(|e| e.into_inner());
        eng.set_cursor_state(visual_slot, state, Some(caption));
    }
    glass.wake();
}

/// Sleep up to `duration_ms` in crisp `10ms` slices, aborting immediately if `kill_switch` trips.
async fn sleep_with_kill_check(duration_ms: u64, kill_switch: &KillSwitch) -> bool {
    if kill_switch.is_tripped() {
        return true;
    }
    let deadline = Instant::now() + Duration::from_millis(duration_ms);
    while Instant::now() < deadline {
        if kill_switch.is_tripped() {
            return true;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        tokio::time::sleep(remaining.min(Duration::from_millis(10))).await;
    }
    kill_switch.is_tripped()
}

// ---------------------------------------------------------------------------
// Command Dispatch
// ---------------------------------------------------------------------------

/// Execute one [`IpcCommand`] against the live daemon [`AppState`].
pub async fn dispatch_ipc_command(state: &AppState, cmd: IpcCommand) -> IpcResponse {
    match cmd {
        IpcCommand::Ping => IpcResponse::Pong {
            version: AETHER_VERSION.to_string(),
            pid: std::process::id(),
        },

        IpcCommand::Status => IpcResponse::Status(Box::new(state.daemon_status())),

        IpcCommand::Observe(req) => {
            let fl_status = state.fl.get_status();
            state.memory.sync_fl_status(&fl_status);
            let obs_runner = state.observer.clone();
            let mem_runner = state.memory.clone();
            let req_clone = req.clone();
            let join_res = tokio::task::spawn_blocking(move || {
                obs_runner.observe(&req_clone, &mem_runner, Some(fl_status))
            })
            .await;
            match join_res {
                Ok(Ok(obs)) => {
                    if req.include_uia {
                        let fg_hwnd = obs
                            .foreground_window
                            .as_ref()
                            .map(|w| w.hwnd)
                            .unwrap_or(0);
                        state.update_cached_uia_for_hwnd(obs.uia_elements.clone(), fg_hwnd);
                    }
                    IpcResponse::Observe(Box::new(obs))
                }
                Ok(Err(err)) => IpcResponse::Error {
                    code: "OBSERVE_FAILED".to_string(),
                    message: err,
                },
                Err(err) => IpcResponse::Error {
                    code: "OBSERVE_FAILED".to_string(),
                    message: format!("Observe worker failed: {err}"),
                },
            }
        }

        IpcCommand::SwarmRun(req) => IpcResponse::SwarmRun(SwarmExecutor::execute(state, req).await),

        IpcCommand::FocusOrOpen(req) => {
            match WindowController::focus_or_open(&req, &state.memory, &state.observer, &state.arbiter)
                .await
            {
                Ok(res) => IpcResponse::FocusOrOpen(res),
                Err(err) => IpcResponse::Error {
                    code: "FOCUS_OR_OPEN_FAILED".to_string(),
                    message: err,
                },
            }
        }

        IpcCommand::FlBeat(req) => match state.fl.generate_beat(&req, &state.memory).await {
            Ok(res) => IpcResponse::FlBeat(res),
            Err(err) => IpcResponse::Error {
                code: "FL_BEAT_FAILED".to_string(),
                message: err,
            },
        },

        IpcCommand::FlMidi {
            command,
            params,
            cc,
            value,
            channel,
        } => match state
            .fl
            .send_command(&command, params, cc, value, channel)
            .await
        {
            Ok(result) => IpcResponse::FlMidi { ok: true, result },
            Err(err) => IpcResponse::Error {
                code: "FL_MIDI_FAILED".to_string(),
                message: err,
            },
        },

        IpcCommand::Remember { key, value } => {
            IpcResponse::Memory(state.memory.remember(key, value))
        }

        IpcCommand::Forget { key } => IpcResponse::Memory(state.memory.forget(&key)),

        IpcCommand::Annotate { marks } => {
            let count = marks.len();
            {
                let mut eng = state.physics.lock().unwrap_or_else(|e| e.into_inner());
                for mark in marks {
                    eng.add_annotation(mark);
                }
            }
            state.glass.wake();
            IpcResponse::Ack {
                message: format!("Displayed {count} Liquid Glass annotation(s)"),
            }
        }

        IpcCommand::ClearAnnotations => {
            {
                let mut eng = state.physics.lock().unwrap_or_else(|e| e.into_inner());
                eng.clear_annotations();
            }
            state.glass.wake();
            IpcResponse::Ack {
                message: "Cleared all screen annotations".to_string(),
            }
        }

        IpcCommand::SetPace { pace } => {
            if let Err(err) = state.config.set_pace(pace) {
                tracing::warn!("Failed persisting pace {pace:?}: {err}");
            }
            {
                let mut eng = state.physics.lock().unwrap_or_else(|e| e.into_inner());
                eng.set_pace(pace);
            }
            state.glass.set_pace_visual(pace);
            state.glass.wake();
            IpcResponse::PaceChanged { pace }
        }

        IpcCommand::SetMode { mode } => {
            if let Err(err) = state.config.set_mode(mode) {
                tracing::warn!("Failed persisting mode {mode:?}: {err}");
            }
            {
                let mut eng = state.physics.lock().unwrap_or_else(|e| e.into_inner());
                eng.set_mode(mode);
            }
            state.glass.set_mode_visual(mode);
            state.glass.wake();
            IpcResponse::ModeChanged { mode }
        }

        IpcCommand::SubmitPrompt(req) => {
            IpcResponse::PromptSubmitted(handle_submit_prompt(state, req).await)
        }

        IpcCommand::ToggleVoiceCall => {
            let voice_state = state.voice.toggle_call();
            state.glass.set_voice_state(voice_state.clone());
            state.glass.wake();
            IpcResponse::Voice {
                state: voice_state,
                voice_enabled: state.config.voice_enabled(),
            }
        }

        IpcCommand::SetVoiceCall { active } => {
            let voice_state = if active {
                state.voice.start_call()
            } else {
                state.voice.end_call()
            };
            state.glass.set_voice_state(voice_state.clone());
            state.glass.wake();
            IpcResponse::Voice {
                state: voice_state,
                voice_enabled: state.config.voice_enabled(),
            }
        }

        IpcCommand::ToggleVoiceMute => {
            let voice_state = state.voice.toggle_mute();
            state.glass.set_voice_state(voice_state.clone());
            state.glass.wake();
            IpcResponse::Voice {
                state: voice_state,
                voice_enabled: state.config.voice_enabled(),
            }
        }

        IpcCommand::ToggleDrawer => {
            state.glass.toggle_drawer();
            IpcResponse::Ack {
                message: "Toggled More Drawer".to_string(),
            }
        }

        IpcCommand::AddCustomTask(task) => match state.config.add_custom_task(task) {
            Ok(tasks) => {
                state.glass.wake();
                IpcResponse::QuickTasks { tasks }
            }
            Err(err) => IpcResponse::Error {
                code: "INVALID_CUSTOM_TASK".to_string(),
                message: err,
            },
        },

        IpcCommand::RemoveCustomTask { id } => match state.config.remove_custom_task(&id) {
            Ok(_) => {
                state.glass.wake();
                IpcResponse::QuickTasks {
                    tasks: state.config.all_quick_tasks(),
                }
            }
            Err(err) => IpcResponse::Error {
                code: "REMOVE_TASK_FAILED".to_string(),
                message: err,
            },
        },

        IpcCommand::ListQuickTasks => IpcResponse::QuickTasks {
            tasks: state.config.all_quick_tasks(),
        },

        IpcCommand::ToggleVoice => {
            let voice_state = state.voice.toggle_listening();
            state.glass.set_voice_state(voice_state.clone());
            state.glass.wake();
            IpcResponse::Voice {
                state: voice_state,
                voice_enabled: state.config.voice_enabled(),
            }
        }

        IpcCommand::EmergencyStop => {
            state.emergency_stop("ipc");
            IpcResponse::Ack {
                message: "Emergency stop executed — all cursors docked and overlay hidden"
                    .to_string(),
            }
        }

        IpcCommand::Shutdown => {
            let _ = state.shutdown_tx.send(true);
            let voice = state.voice.clone();
            let ks = Arc::clone(&state.kill_switch);
            let glass = state.glass.clone();
            tokio::task::spawn_blocking(move || {
                voice.shutdown();
                ks.shutdown();
                glass.shutdown();
            });
            IpcResponse::Ack {
                message: "Aether daemon shutting down".to_string(),
            }
        }
    }
}

fn schedule_shimmer_timeout(state: &AppState, expected_gen: u64) {
    let physics = Arc::clone(&state.physics);
    let glass = state.glass.clone();
    let pending = Arc::clone(&state.pending_prompts);
    let shimmer_gen = Arc::clone(&state.shimmer_gen);
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(2500)).await;
        if shimmer_gen.load(Ordering::Acquire) != expected_gen {
            return;
        }
        let still_waiting = pending
            .lock()
            .map(|q| !q.is_empty())
            .unwrap_or(false);
        if still_waiting && shimmer_gen.load(Ordering::Acquire) == expected_gen {
            if let Ok(mut eng) = physics.lock() {
                eng.set_thinking_shimmer(false);
            }
            glass.wake();
        }
    });
}

/// `<10ms` instant Live Voice & Quick Task command router:
/// 1. Explicit `quick_task_id` (`resolve_url` -> immediate `FocusOrOpen`, or `resolve_prompt` -> queue).
/// 2. Fresh UIA + live `open_windows` routed via `instant::try_route_instant_with_windows`.
/// 3. Smooth watchable Skydive glide before clicking/invoking UIA targets.
/// 4. Otherwise sets `thinking_shimmer = true` (auto-clearing after `2.5s`) and queues for Antigravity MCP.
async fn handle_submit_prompt(state: &AppState, req: PromptSubmitRequest) -> PromptSubmitResult {
    let started = Instant::now();
    let active_mode = req.mode.unwrap_or_else(|| state.config.mode());
    let active_pace = state.config.pace();
    let trimmed = req.text.trim().to_string();

    // 1. Explicit Quick Drawer task resolution
    if let Some(ref task_id) = req.quick_task_id {
        if let Some(task) = state
            .config
            .all_quick_tasks()
            .into_iter()
            .find(|t| t.id.eq_ignore_ascii_case(task_id))
        {
            if let Some(resolved_url) = task.resolve_url(&trimmed) {
                let app = task
                    .app_name
                    .clone()
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| "chrome".to_string());
                let f_req = FocusOrOpenRequest {
                    app,
                    title_hint: None,
                    url: Some(resolved_url.clone()),
                    args: Vec::new(),
                    launch_if_missing: true,
                };
                return match WindowController::focus_or_open(
                    &f_req,
                    &state.memory,
                    &state.observer,
                    &state.arbiter,
                )
                .await
                {
                    Ok(res) if res.ok => PromptSubmitResult {
                        ok: true,
                        route: PromptRouteKind::InstantLocal,
                        mode: active_mode,
                        handled_instantly: true,
                        elapsed_ms: started.elapsed().as_millis() as u64,
                        summary: format!("{} -> {resolved_url}", task.title),
                        queued_prompt_id: None,
                        error: None,
                    },
                    Ok(res) => PromptSubmitResult {
                        ok: false,
                        route: PromptRouteKind::InstantLocal,
                        mode: active_mode,
                        handled_instantly: true,
                        elapsed_ms: started.elapsed().as_millis() as u64,
                        summary: format!("Failed opening {}", task.title),
                        queued_prompt_id: None,
                        error: res.error,
                    },
                    Err(err) => PromptSubmitResult {
                        ok: false,
                        route: PromptRouteKind::InstantLocal,
                        mode: active_mode,
                        handled_instantly: true,
                        elapsed_ms: started.elapsed().as_millis() as u64,
                        summary: format!("Failed opening {}", task.title),
                        queued_prompt_id: None,
                        error: Some(err),
                    },
                };
            }
            if let Some(expanded) = task.resolve_prompt(&trimmed) {
                let queued = PromptSubmitRequest {
                    text: expanded.clone(),
                    mode: Some(active_mode),
                    quick_task_id: None,
                    from_voice: req.from_voice,
                };
                let qid = state.enqueue_pending_prompt(queued);
                let shimmer_gen = state.enable_thinking_shimmer();
                schedule_shimmer_timeout(state, shimmer_gen);
                return PromptSubmitResult {
                    ok: true,
                    route: PromptRouteKind::QueuedForBrain,
                    mode: active_mode,
                    handled_instantly: false,
                    elapsed_ms: started.elapsed().as_millis() as u64,
                    summary: format!("Queued '{}' for Antigravity", expanded),
                    queued_prompt_id: Some(qid),
                    error: None,
                };
            }
        }
    }

    // 2. Refresh live window list & stale/empty UIA cache off the Tokio runtime
    let (open_windows, cached_uia) = state.fresh_windows_and_uia().await;
    let custom_tasks = state.config.custom_tasks();

    if let Some(route) = try_route_instant_with_windows(
        &trimmed,
        &cached_uia,
        &open_windows,
        &state.memory,
        &custom_tasks,
    ) {
        match route {
            InstantRoute::EmergencyStop { reason } => {
                state.emergency_stop(&reason);
                return PromptSubmitResult {
                    ok: true,
                    route: PromptRouteKind::EmergencyStop,
                    mode: active_mode,
                    handled_instantly: true,
                    elapsed_ms: started.elapsed().as_millis() as u64,
                    summary: format!("Emergency stop ({reason})"),
                    queued_prompt_id: None,
                    error: None,
                };
            }

            InstantRoute::FocusOrOpen(f_req) => {
                let desc = match f_req.url.as_deref() {
                    Some(u) => format!("Open {} -> {u}", f_req.app),
                    None => format!("Focus or open {}", f_req.app),
                };
                return match WindowController::focus_or_open(
                    &f_req,
                    &state.memory,
                    &state.observer,
                    &state.arbiter,
                )
                .await
                {
                    Ok(res) if res.ok => {
                        state.glass.set_voice_state(if state.voice.is_call_active() {
                            VoiceState::SpeakingFeedback { text: desc.clone() }
                        } else {
                            state.voice.state()
                        });
                        PromptSubmitResult {
                            ok: true,
                            route: PromptRouteKind::InstantLocal,
                            mode: active_mode,
                            handled_instantly: true,
                            elapsed_ms: started.elapsed().as_millis() as u64,
                            summary: desc,
                            queued_prompt_id: None,
                            error: None,
                        }
                    }
                    Ok(res) => PromptSubmitResult {
                        ok: false,
                        route: PromptRouteKind::InstantLocal,
                        mode: active_mode,
                        handled_instantly: true,
                        elapsed_ms: started.elapsed().as_millis() as u64,
                        summary: desc,
                        queued_prompt_id: None,
                        error: res.error,
                    },
                    Err(err) => PromptSubmitResult {
                        ok: false,
                        route: PromptRouteKind::InstantLocal,
                        mode: active_mode,
                        handled_instantly: true,
                        elapsed_ms: started.elapsed().as_millis() as u64,
                        summary: desc,
                        queued_prompt_id: None,
                        error: Some(err),
                    },
                };
            }

            InstantRoute::Annotate { marks, summary } => {
                {
                    let mut eng = state.physics.lock().unwrap_or_else(|e| e.into_inner());
                    for mark in marks {
                        eng.add_annotation(mark);
                    }
                }
                state.glass.wake();
                state.memory.record_action(summary.clone(), true);
                return PromptSubmitResult {
                    ok: true,
                    route: PromptRouteKind::Annotate,
                    mode: active_mode,
                    handled_instantly: true,
                    elapsed_ms: started.elapsed().as_millis() as u64,
                    summary,
                    queued_prompt_id: None,
                    error: None,
                };
            }

            InstantRoute::Actions {
                actions,
                summary,
                uia_element_id,
            } => {
                // Watchable Skydive UIA click: glide fully to target -> invoke/click + ripple -> 55ms beat -> return!
                if let Some(el_id) = uia_element_id {
                    if let Some(el) = cached_uia.iter().find(|e| e.id == el_id) {
                        state.kill_switch.reset_for_run();
                        let _active_guard = ActiveAgentsGuard::acquire(&state.kill_switch);
                        let (screen_w, screen_h, _) = state.arbiter.screen_metrics();
                        let (px, py) =
                            norm_to_px(el.norm_x as f32, el.norm_y as f32, screen_w, screen_h);
                        let wait_ms = {
                            let mut eng = state.physics.lock().unwrap_or_else(|e| e.into_inner());
                            eng.set_mode(OperatingMode::Skydive);
                            eng.set_pace(active_pace);
                            eng.launch_cursor(
                                0,
                                px,
                                py,
                                CursorRole::Navigator,
                                Some("Skydive"),
                                None,
                                Some(&summary),
                            );
                            eng.recommended_launch_wait_ms(0)
                        };
                        state.glass.wake();

                        if sleep_with_kill_check(wait_ms, &state.kill_switch).await {
                            state.emergency_stop("killed_in_flight");
                            return PromptSubmitResult {
                                ok: false,
                                route: PromptRouteKind::EmergencyStop,
                                mode: active_mode,
                                handled_instantly: true,
                                elapsed_ms: started.elapsed().as_millis() as u64,
                                summary: "Stopped during glide".to_string(),
                                queued_prompt_id: None,
                                error: Some("Aborted by user".to_string()),
                            };
                        }

                        trigger_visual_click(&state.physics, &state.glass, 0, Some((px, py)), &summary);
                        let obs = state.observer.clone();
                        let invoked = matches!(
                            tokio::task::spawn_blocking(move || obs.try_uia_invoke(el_id)).await,
                            Ok(Ok(true))
                        );
                        if !invoked {
                            let _ = state
                                .arbiter
                                .click_px(px, py, MouseButton::Left, active_pace.click_hold_ms())
                                .await;
                        }
                        let _ = sleep_with_kill_check(55, &state.kill_switch).await;
                        {
                            let mut eng = state.physics.lock().unwrap_or_else(|e| e.into_inner());
                            eng.return_cursor_to_dock(0);
                        }
                        state.glass.wake();
                        state.memory.record_action(summary.clone(), true);
                        return PromptSubmitResult {
                            ok: true,
                            route: PromptRouteKind::InstantLocal,
                            mode: active_mode,
                            handled_instantly: true,
                            elapsed_ms: started.elapsed().as_millis() as u64,
                            summary,
                            queued_prompt_id: None,
                            error: None,
                        };
                    }
                }

                // Execute action sequence on Skydive slot 0 using the user's selected Cursor Speed
                let swarm_req = SwarmRunRequest {
                    mode: Some(OperatingMode::Skydive),
                    lanes: Vec::new(),
                    actions,
                    pace: Some(active_pace),
                    return_to_dock: true,
                    annotations: Vec::new(),
                    goal_summary: Some(summary.clone()),
                };
                let res = SwarmExecutor::execute(state, swarm_req).await;
                return PromptSubmitResult {
                    ok: res.ok,
                    route: PromptRouteKind::InstantLocal,
                    mode: active_mode,
                    handled_instantly: true,
                    elapsed_ms: started.elapsed().as_millis() as u64,
                    summary,
                    queued_prompt_id: None,
                    error: res.error,
                };
            }

            InstantRoute::QuickTaskPrompt {
                expanded_prompt, ..
            } => {
                let queued = PromptSubmitRequest {
                    text: expanded_prompt.clone(),
                    mode: Some(active_mode),
                    quick_task_id: None,
                    from_voice: req.from_voice,
                };
                let qid = state.enqueue_pending_prompt(queued);
                let shimmer_gen = state.enable_thinking_shimmer();
                schedule_shimmer_timeout(state, shimmer_gen);
                return PromptSubmitResult {
                    ok: true,
                    route: PromptRouteKind::QueuedForBrain,
                    mode: active_mode,
                    handled_instantly: false,
                    elapsed_ms: started.elapsed().as_millis() as u64,
                    summary: format!("Queued '{}' for Antigravity", expanded_prompt),
                    queued_prompt_id: Some(qid),
                    error: None,
                };
            }
        }
    }

    // 3. Complex/agentic prompt -> enable thinking shimmer (auto-clears after 2.5s) & queue for Antigravity MCP
    let queued = PromptSubmitRequest {
        text: trimmed.clone(),
        mode: Some(active_mode),
        quick_task_id: req.quick_task_id,
        from_voice: req.from_voice,
    };
    let qid = state.enqueue_pending_prompt(queued);
    let shimmer_gen = state.enable_thinking_shimmer();
    schedule_shimmer_timeout(state, shimmer_gen);

    PromptSubmitResult {
        ok: true,
        route: PromptRouteKind::QueuedForBrain,
        mode: active_mode,
        handled_instantly: false,
        elapsed_ms: started.elapsed().as_millis() as u64,
        summary: format!("Queued prompt for Antigravity ({trimmed})"),
        queued_prompt_id: Some(qid),
        error: None,
    }
}

// ---------------------------------------------------------------------------
// Loopback HTTP/1.1 Server (`GET /health`, `POST /rpc`, `POST /mcp`)
// ---------------------------------------------------------------------------

/// Bind and serve the loopback HTTP/1.1 IPC + Streamable HTTP MCP server until shutdown.
pub async fn run_http_server(
    state: Arc<AppState>,
    mut shutdown_rx: watch::Receiver<bool>,
) -> Result<(), String> {
    let bind_addr = state.ipc_addr.clone();
    let listener = TcpListener::bind(&bind_addr)
        .await
        .map_err(|e| format!("Failed to bind local IPC server on {bind_addr}: {e}"))?;

    tracing::info!("Aether v{AETHER_VERSION} loopback IPC + Streamable HTTP MCP listening on http://{bind_addr}");

    let mut conns = tokio::task::JoinSet::new();

    loop {
        while conns.try_join_next().is_some() {}
        tokio::select! {
            changed = shutdown_rx.changed() => {
                if changed.is_err() || *shutdown_rx.borrow() {
                    tracing::info!("Stopping local IPC server on shutdown signal");
                    break;
                }
            }
            accept_res = listener.accept() => {
                match accept_res {
                    Ok((stream, _peer)) => {
                        let st = Arc::clone(&state);
                        conns.spawn(async move {
                            if let Err(err) = handle_http_connection(stream, st).await {
                                tracing::debug!("IPC HTTP connection closed with note: {err}");
                            }
                        });
                    }
                    Err(err) => {
                        tracing::warn!("IPC accept error: {err}");
                        tokio::time::sleep(Duration::from_millis(25)).await;
                    }
                }
            }
        }
    }

    let drain_deadline = tokio::time::Instant::now() + Duration::from_millis(250);
    while !conns.is_empty() {
        let now = tokio::time::Instant::now();
        if now >= drain_deadline {
            conns.abort_all();
            break;
        }
        if tokio::time::timeout(drain_deadline - now, conns.join_next())
            .await
            .is_err()
        {
            conns.abort_all();
            break;
        }
    }

    Ok(())
}

struct ParsedHttpRequest {
    method: String,
    path: String,
    body: Vec<u8>,
}

async fn handle_http_connection(mut stream: TcpStream, state: Arc<AppState>) -> Result<(), String> {
    let _ = stream.set_nodelay(true);
    let req = read_http_request(&mut stream).await?;
    let clean_path = req.path.split('?').next().unwrap_or(&req.path);

    match (req.method.as_str(), clean_path) {
        ("OPTIONS", _) => {
            write_http_response(&mut stream, 204, "No Content", "text/plain", b"").await
        }

        ("GET", "/health") | ("GET", "/") => {
            let status = state.daemon_status();
            let body = serde_json::to_vec(&status).unwrap_or_else(|_| b"{}".to_vec());
            write_http_response(&mut stream, 200, "OK", "application/json", &body).await
        }

        ("GET", "/pending_prompts") => {
            let prompts = state.peek_pending_prompts();
            let body = serde_json::to_vec(&prompts).unwrap_or_else(|_| b"[]".to_vec());
            write_http_response(&mut stream, 200, "OK", "application/json", &body).await
        }

        ("GET", "/drain_pending_prompts") => {
            let prompts = state.drain_pending_prompts();
            let body = serde_json::to_vec(&prompts).unwrap_or_else(|_| b"[]".to_vec());
            write_http_response(&mut stream, 200, "OK", "application/json", &body).await
        }

        ("POST", "/rpc") => {
            let resp_bytes = handle_rpc_http_body(&state, &req.body).await;
            write_http_response(&mut stream, 200, "OK", "application/json", &resp_bytes).await
        }

        ("POST", "/mcp") => {
            let body_str = match String::from_utf8(req.body) {
                Ok(s) => s,
                Err(e) => {
                    let err_body = json!({
                        "jsonrpc": "2.0",
                        "id": null,
                        "error": { "code": -32700, "message": format!("Invalid UTF-8: {e}") }
                    })
                    .to_string();
                    return write_http_response(
                        &mut stream,
                        400,
                        "Bad Request",
                        "application/json",
                        err_body.as_bytes(),
                    )
                    .await;
                }
            };

            match crate::mcp::handle_jsonrpc_message(&body_str, state.as_ref()).await {
                Some(json_resp) => {
                    write_http_response(
                        &mut stream,
                        200,
                        "OK",
                        "application/json",
                        json_resp.as_bytes(),
                    )
                    .await
                }
                None => {
                    // Streamable HTTP MCP spec: notifications return `202 Accepted` with empty body.
                    write_http_response(&mut stream, 202, "Accepted", "application/json", b"").await
                }
            }
        }

        ("GET", "/mcp") => {
            let body = json!({
                "error": "Streamable HTTP MCP expects JSON-RPC POST requests at /mcp"
            })
            .to_string();
            write_http_response(
                &mut stream,
                405,
                "Method Not Allowed",
                "application/json",
                body.as_bytes(),
            )
            .await
        }

        _ => {
            let body = json!({ "error": "Not Found", "path": clean_path }).to_string();
            write_http_response(
                &mut stream,
                404,
                "Not Found",
                "application/json",
                body.as_bytes(),
            )
            .await
        }
    }
}

/// Parse and execute a `POST /rpc` body (accepts bare `IpcCommand`, `IpcRequestEnvelope`,
/// or shortcut commands `{"cmd":"stop"}`, `{"cmd":"test_burst"}`, `{"cmd":"toggle_popover"}`).
async fn handle_rpc_http_body(state: &AppState, body: &[u8]) -> Vec<u8> {
    let parsed_val: Value = match serde_json::from_slice(body) {
        Ok(v) => v,
        Err(err) => {
            return serde_json::to_vec(&IpcResponse::Error {
                code: "INVALID_JSON".to_string(),
                message: format!("Invalid JSON body on /rpc: {err}"),
            })
            .unwrap_or_default();
        }
    };

    // 1. Envelope format: `{"request_id": "...", "command": {...}}`
    if parsed_val.get("request_id").is_some() && parsed_val.get("command").is_some() {
        match serde_json::from_value::<IpcRequestEnvelope>(parsed_val) {
            Ok(env) => {
                let response = dispatch_ipc_command(state, env.command).await;
                let ok = !matches!(response, IpcResponse::Error { .. });
                let resp_env = IpcResponseEnvelope {
                    request_id: env.request_id,
                    ok,
                    response,
                };
                return serde_json::to_vec(&resp_env).unwrap_or_default();
            }
            Err(err) => {
                return serde_json::to_vec(&IpcResponse::Error {
                    code: "INVALID_ENVELOPE".to_string(),
                    message: format!("Invalid IpcRequestEnvelope: {err}"),
                })
                .unwrap_or_default();
            }
        }
    }

    // 2. Shortcut control commands (`stop`, `test_burst`, `toggle_popover`)
    if let Some(cmd_str) = parsed_val.get("cmd").and_then(Value::as_str) {
        match cmd_str {
            "stop" => {
                let resp = dispatch_ipc_command(state, IpcCommand::EmergencyStop).await;
                return serde_json::to_vec(&resp).unwrap_or_default();
            }
            "test_burst" => {
                let res = SwarmExecutor::run_test_burst(state).await;
                return serde_json::to_vec(&IpcResponse::SwarmRun(res)).unwrap_or_default();
            }
            "toggle_popover" => {
                state.glass.toggle_popover();
                return serde_json::to_vec(&IpcResponse::Ack {
                    message: "Toggled right-side Liquid Glass dock popover".to_string(),
                })
                .unwrap_or_default();
            }
            _ => {}
        }
    }

    // 3. Direct `IpcCommand`
    match serde_json::from_value::<IpcCommand>(parsed_val) {
        Ok(cmd) => {
            let resp = dispatch_ipc_command(state, cmd).await;
            serde_json::to_vec(&resp).unwrap_or_default()
        }
        Err(err) => serde_json::to_vec(&IpcResponse::Error {
            code: "INVALID_COMMAND".to_string(),
            message: format!("Invalid IpcCommand payload: {err}"),
        })
        .unwrap_or_default(),
    }
}

async fn read_http_request(stream: &mut TcpStream) -> Result<ParsedHttpRequest, String> {
    let mut raw = Vec::with_capacity(4096);
    let mut chunk = [0u8; 4096];

    let header_end = loop {
        if let Some(pos) = find_header_end(&raw) {
            break pos;
        }
        if raw.len() >= MAX_HTTP_HEADER_BYTES {
            return Err("HTTP headers exceeded 64 KiB limit".to_string());
        }
        let n = tokio::time::timeout(Duration::from_secs(10), stream.read(&mut chunk))
            .await
            .map_err(|_| "Timed out reading HTTP headers".to_string())?
            .map_err(|e| format!("Socket read error: {e}"))?;
        if n == 0 {
            return Err("Client closed connection before completing HTTP headers".to_string());
        }
        raw.extend_from_slice(&chunk[..n]);
    };

    let header_str = String::from_utf8_lossy(&raw[..header_end]).to_string();
    let mut lines = header_str.split("\r\n");
    let request_line = lines.next().unwrap_or("");
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("GET").to_ascii_uppercase();
    let path = parts.next().unwrap_or("/").to_string();

    let mut content_length: Option<usize> = None;
    let mut is_chunked = false;
    let mut expect_continue = false;

    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            let key = k.trim().to_ascii_lowercase();
            let val = v.trim();
            if key == "content-length" {
                content_length = val.parse::<usize>().ok();
            } else if key == "transfer-encoding" && val.to_ascii_lowercase().contains("chunked") {
                is_chunked = true;
            } else if key == "expect" && val.eq_ignore_ascii_case("100-continue") {
                expect_continue = true;
            }
        }
    }

    if expect_continue {
        let _ = stream.write_all(b"HTTP/1.1 100 Continue\r\n\r\n").await;
    }

    let mut body = raw[(header_end + 4)..].to_vec();

    if is_chunked {
        while !chunked_body_complete(&body) {
            if body.len() >= MAX_HTTP_BODY_BYTES {
                return Err("Chunked HTTP body exceeded limit".to_string());
            }
            let n = tokio::time::timeout(Duration::from_secs(15), stream.read(&mut chunk))
                .await
                .map_err(|_| "Timed out reading chunked body".to_string())?
                .map_err(|e| format!("Socket read error: {e}"))?;
            if n == 0 {
                break;
            }
            body.extend_from_slice(&chunk[..n]);
        }
        body = decode_chunked_body(&body)?;
    } else if let Some(expected_len) = content_length {
        if expected_len > MAX_HTTP_BODY_BYTES {
            return Err("HTTP Content-Length exceeded 16 MiB limit".to_string());
        }
        while body.len() < expected_len {
            let n = tokio::time::timeout(Duration::from_secs(15), stream.read(&mut chunk))
                .await
                .map_err(|_| "Timed out reading HTTP body".to_string())?
                .map_err(|e| format!("Socket read error: {e}"))?;
            if n == 0 {
                break;
            }
            body.extend_from_slice(&chunk[..n]);
        }
        body.truncate(expected_len);
    }

    Ok(ParsedHttpRequest { method, path, body })
}

async fn write_http_response(
    stream: &mut TcpStream,
    status: u16,
    reason: &str,
    content_type: &str,
    body: &[u8],
) -> Result<(), String> {
    let header = format!(
        "HTTP/1.1 {status} {reason}\r\n\
         Content-Type: {content_type}\r\n\
         Content-Length: {}\r\n\
         Access-Control-Allow-Origin: http://127.0.0.1\r\n\
         Access-Control-Allow-Methods: GET, POST, OPTIONS\r\n\
         Access-Control-Allow-Headers: Content-Type, Accept, MCP-Protocol-Version, Mcp-Session-Id\r\n\
         Cache-Control: no-store\r\n\
         Connection: close\r\n\r\n",
        body.len()
    );
    stream
        .write_all(header.as_bytes())
        .await
        .map_err(|e| format!("HTTP write header error: {e}"))?;
    if !body.is_empty() {
        stream
            .write_all(body)
            .await
            .map_err(|e| format!("HTTP write body error: {e}"))?;
    }
    stream
        .flush()
        .await
        .map_err(|e| format!("HTTP flush error: {e}"))?;
    Ok(())
}

fn find_header_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n")
}

fn chunked_body_complete(buf: &[u8]) -> bool {
    buf.windows(5).any(|w| w == b"0\r\n\r\n")
}

fn decode_chunked_body(buf: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < buf.len() {
        let Some(crlf_rel) = buf[i..].windows(2).position(|w| w == b"\r\n") else {
            break;
        };
        let size_line = String::from_utf8_lossy(&buf[i..i + crlf_rel]);
        let size_hex = size_line.split(';').next().unwrap_or("").trim();
        let size = usize::from_str_radix(size_hex, 16)
            .map_err(|e| format!("Invalid chunked encoding size '{size_hex}': {e}"))?;
        i += crlf_rel + 2;
        if size == 0 {
            break;
        }
        if i + size > buf.len() {
            out.extend_from_slice(&buf[i..]);
            break;
        }
        out.extend_from_slice(&buf[i..i + size]);
        i += size;
        if i + 2 <= buf.len() && &buf[i..i + 2] == b"\r\n" {
            i += 2;
        }
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// Local IPC HTTP Client & Auto-Spawn Daemon Wake (`--mcp` + Single Instance)
// ---------------------------------------------------------------------------

/// Query `GET /health` on an explicit loopback Aether daemon address.
pub async fn ipc_client_health_at(addr: &str) -> Result<DaemonStatus, String> {
    let body = http_client_exchange(addr, "GET", "/health", &[], Duration::from_secs(2)).await?;
    serde_json::from_slice::<DaemonStatus>(&body)
        .map_err(|e| format!("Failed parsing /health JSON from {addr}: {e}"))
}

/// Query `GET /health` on the local Aether daemon (`127.0.0.1:47821`).
pub async fn ipc_client_health() -> Result<DaemonStatus, String> {
    let addr = ipc_addr();
    ipc_client_health_at(&addr).await
}

/// Send an [`IpcCommand`] to the local Aether daemon via `POST /rpc` and return its [`IpcResponse`].
pub async fn ipc_client_call(cmd: IpcCommand) -> Result<IpcResponse, String> {
    let addr = ipc_addr();
    let payload =
        serde_json::to_vec(&cmd).map_err(|e| format!("Failed serializing IpcCommand: {e}"))?;
    let body = http_client_exchange(&addr, "POST", "/rpc", &payload, Duration::from_secs(60))
        .await?;
    serde_json::from_slice::<IpcResponse>(&body)
        .map_err(|e| format!("Failed parsing IpcResponse from {addr}: {e}"))
}

/// Query `GET /pending_prompts` on the local Aether daemon (`127.0.0.1:47821`).
pub async fn ipc_client_pending_prompts() -> Result<Vec<PromptSubmitRequest>, String> {
    let addr = ipc_addr();
    let body = http_client_exchange(&addr, "GET", "/pending_prompts", &[], Duration::from_secs(2))
        .await?;
    serde_json::from_slice::<Vec<PromptSubmitRequest>>(&body)
        .map_err(|e| format!("Failed parsing /pending_prompts JSON from {addr}: {e}"))
}

/// Drain queued prompts via `GET /drain_pending_prompts` on the local Aether daemon.
pub async fn ipc_client_drain_pending_prompts() -> Result<Vec<PromptSubmitRequest>, String> {
    let addr = ipc_addr();
    let body = http_client_exchange(
        &addr,
        "GET",
        "/drain_pending_prompts",
        &[],
        Duration::from_secs(2),
    )
    .await?;
    serde_json::from_slice::<Vec<PromptSubmitRequest>>(&body)
        .map_err(|e| format!("Failed parsing /drain_pending_prompts JSON from {addr}: {e}"))
}

/// Ask an already-running Aether GUI daemon to toggle its right-side Liquid Glass status popover.
pub async fn ipc_client_toggle_popover() -> Result<(), String> {
    let addr = ipc_addr();
    let payload = br#"{"cmd":"toggle_popover"}"#;
    let _ = http_client_exchange(&addr, "POST", "/rpc", payload, Duration::from_secs(2)).await?;
    Ok(())
}

/// Ensure the local Aether GUI Daemon is listening on `127.0.0.1:47821`.
///
/// When `Aether.exe --mcp` is spawned by Antigravity and the GUI daemon is not yet running,
/// this spawns `current_exe()` detached in GUI Daemon mode and waits up to 2 seconds for
/// `GET /health` so the right-side Liquid Glass cursor dock wakes up automatically!
pub async fn ensure_daemon_running() -> Result<(), String> {
    if ipc_client_health().await.is_ok() {
        return Ok(());
    }

    let exe = std::env::current_exe()
        .map_err(|e| format!("Failed resolving current Aether executable for daemon spawn: {e}"))?;

    spawn_detached_gui_daemon(&exe)?;

    let deadline = Instant::now() + Duration::from_millis(2000);
    while Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(50)).await;
        if ipc_client_health().await.is_ok() {
            return Ok(());
        }
    }

    Err(format!(
        "Timed out after 2s waiting for Aether GUI daemon on http://{}",
        ipc_addr()
    ))
}

fn spawn_detached_gui_daemon(exe: &std::path::Path) -> Result<(), String> {
    use std::process::{Command, Stdio};

    let mut cmd = Command::new(exe);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // DETACHED_PROCESS (0x0000_0008) | CREATE_NO_WINDOW (0x0800_0000) | CREATE_NEW_PROCESS_GROUP (0x0000_0200)
        const FLAGS: u32 = 0x0800_0208;
        cmd.creation_flags(FLAGS);
    }

    cmd.spawn()
        .map(|_| ())
        .map_err(|e| format!("Failed spawning Aether GUI daemon ({}): {e}", exe.display()))
}

async fn http_client_exchange(
    addr: &str,
    method: &str,
    path: &str,
    body: &[u8],
    timeout: Duration,
) -> Result<Vec<u8>, String> {
    let mut stream = tokio::time::timeout(Duration::from_millis(500), TcpStream::connect(addr))
        .await
        .map_err(|_| format!("Timed out connecting to Aether daemon at {addr}"))?
        .map_err(|e| format!("Could not connect to Aether daemon at {addr}: {e}"))?;

    let _ = stream.set_nodelay(true);

    let req_header = format!(
        "{method} {path} HTTP/1.1\r\n\
         Host: {addr}\r\n\
         Content-Type: application/json\r\n\
         Content-Length: {}\r\n\
         Connection: close\r\n\r\n",
        body.len()
    );

    tokio::time::timeout(timeout, async {
        stream
            .write_all(req_header.as_bytes())
            .await
            .map_err(|e| format!("HTTP client write error: {e}"))?;
        if !body.is_empty() {
            stream
                .write_all(body)
                .await
                .map_err(|e| format!("HTTP client body write error: {e}"))?;
        }
        stream
            .flush()
            .await
            .map_err(|e| format!("HTTP client flush error: {e}"))?;

        let mut resp_buf = Vec::with_capacity(4096);
        stream
            .read_to_end(&mut resp_buf)
            .await
            .map_err(|e| format!("HTTP client read error: {e}"))?;

        let Some(hdr_end) = find_header_end(&resp_buf) else {
            return Err("Malformed HTTP response from Aether daemon".to_string());
        };
        let hdr_text = String::from_utf8_lossy(&resp_buf[..hdr_end]);
        let status_code = hdr_text
            .lines()
            .next()
            .and_then(|l| l.split_whitespace().nth(1))
            .and_then(|s| s.parse::<u16>().ok())
            .unwrap_or(500);

        let resp_body = resp_buf[(hdr_end + 4)..].to_vec();
        if status_code >= 400 {
            let text = String::from_utf8_lossy(&resp_body);
            return Err(format!("HTTP {status_code} from {addr}{path}: {text}"));
        }
        Ok(resp_body)
    })
    .await
    .map_err(|_| format!("Timed out waiting for response from {addr}{path}"))?
}

/// Helper to construct a default `ObserveRequest` cleanly when needed by callers.
pub fn default_observe_request() -> ObserveRequest {
    ObserveRequest::default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::ScreenRect;
    use crate::physics::PhysicsEngine;

    fn build_test_state(bind_addr: String) -> (Arc<AppState>, watch::Receiver<bool>) {
        let config = ConfigStore::new_in_memory(crate::config::AetherConfig::default());
        let kill_switch = KillSwitch::new();
        let arbiter = PhysicalInputArbiter::new(Arc::clone(&kill_switch));
        let observer = DesktopObserver::new();
        let memory = SessionMemory::new();
        let fl = FlStudioEngine::new();
        let physics = PhysicsEngine::shared_with_mode(1920, 1080, config.mode());
        let voice = VoiceEngine::new(
            config.clone(),
            Arc::clone(&physics),
            Arc::new(|_req| {}),
        );
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let quit_tx = shutdown_tx.clone();
        let glass = GlassEngineHandle::spawn(
            Arc::clone(&physics),
            Arc::clone(&kill_switch),
            Arc::new(move || {
                let _ = quit_tx.send(true);
            }),
        );

        let state = Arc::new(AppState {
            started_at: Instant::now(),
            ipc_addr: bind_addr,
            config,
            voice,
            pending_prompts: Arc::new(Mutex::new(VecDeque::new())),
            cached_uia: Arc::new(Mutex::new(Vec::new())),
            cached_uia_meta: Arc::new(Mutex::new(None)),
            shimmer_gen: Arc::new(AtomicU64::new(0)),
            physics,
            memory,
            kill_switch,
            arbiter,
            observer,
            glass,
            fl,
            shutdown_tx,
        });
        (state, shutdown_rx)
    }

    #[test]
    fn decodes_http_chunked_body_cleanly() {
        let raw = b"7\r\n{\"ok\": \r\n5\r\ntrue}\r\n0\r\n\r\n";
        assert!(chunked_body_complete(raw));
        let decoded = decode_chunked_body(raw).expect("valid chunked body");
        assert_eq!(String::from_utf8(decoded).unwrap(), "{\"ok\": true}");
    }

    #[tokio::test]
    async fn swarm_executor_launches_requested_cursors_and_recalls_to_dock() {
        let (state, _rx) = build_test_state("127.0.0.1:0".to_string());

        let req = SwarmRunRequest {
            mode: Some(crate::protocol::OperatingMode::Burst),
            lanes: vec![
                CursorLane {
                    slot: Some(0),
                    name: Some("Navigator".to_string()),
                    role: CursorRole::Navigator,
                    color_hex: None,
                    actions: vec![SwarmAction::Click {
                        x: 250.0,
                        y: 300.0,
                        raw_px: false,
                        label: Some("Btn A".to_string()),
                    }],
                },
                CursorLane {
                    slot: Some(2),
                    name: Some("Worker 3".to_string()),
                    role: CursorRole::Worker,
                    color_hex: None,
                    actions: vec![
                        SwarmAction::Wait {
                            duration_ms: 15,
                            label: Some("Sync".to_string()),
                        },
                        SwarmAction::Click {
                            x: 700.0,
                            y: 500.0,
                            raw_px: false,
                            label: Some("Btn B".to_string()),
                        },
                    ],
                },
            ],
            actions: Vec::new(),
            pace: Some(PaceMode::Insane),
            return_to_dock: true,
            annotations: Vec::new(),
            goal_summary: Some("Parallel 2-cursor test".to_string()),
        };

        let res = SwarmExecutor::execute(&state, req).await;
        assert!(res.ok, "expected ok swarm run, got err={:?}", res.error);
        assert!(!res.killed_by_user);
        assert_eq!(res.lanes_used, 2);
        assert_eq!(res.total_actions_executed, 3);
        assert_eq!(res.lane_results.len(), 2);

        // Verify SessionMemory logged the wave
        let snap = state.memory.snapshot();
        assert!(
            snap.recent_actions
                .iter()
                .any(|a| a.summary.contains("Parallel 2-cursor test")),
            "expected swarm wave recorded in SessionMemory"
        );
        state.request_shutdown();
    }

    #[tokio::test]
    async fn loopback_http_server_serves_health_rpc_and_streamable_mcp() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        drop(listener);

        let addr_str = addr.to_string();
        let (state, shutdown_rx) = build_test_state(addr_str.clone());
        let server_state = Arc::clone(&state);
        let server_task = tokio::spawn(async move {
            let _ = run_http_server(server_state, shutdown_rx).await;
        });

        // Wait briefly for listener bind
        let mut ready = false;
        for _ in 0..40 {
            if http_client_exchange(&addr_str, "GET", "/health", &[], Duration::from_millis(300))
                .await
                .is_ok()
            {
                ready = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(ready, "HTTP IPC server failed to come up on {addr_str}");

        // 1. GET /health
        let health_bytes =
            http_client_exchange(&addr_str, "GET", "/health", &[], Duration::from_secs(2))
                .await
                .expect("GET /health");
        let status: DaemonStatus = serde_json::from_slice(&health_bytes).unwrap();
        assert_eq!(status.version, AETHER_VERSION);

        // 2. POST /rpc Ping
        let ping_body = serde_json::to_vec(&IpcCommand::Ping).unwrap();
        let rpc_bytes =
            http_client_exchange(&addr_str, "POST", "/rpc", &ping_body, Duration::from_secs(2))
                .await
                .expect("POST /rpc ping");
        let rpc_resp: IpcResponse = serde_json::from_slice(&rpc_bytes).unwrap();
        assert!(matches!(rpc_resp, IpcResponse::Pong { .. }));

        // 3. POST /mcp Streamable HTTP tools/list
        let mcp_req = json!({
            "jsonrpc": "2.0",
            "id": 7,
            "method": "tools/list",
            "params": {}
        })
        .to_string();
        let mcp_bytes = http_client_exchange(
            &addr_str,
            "POST",
            "/mcp",
            mcp_req.as_bytes(),
            Duration::from_secs(2),
        )
        .await
        .expect("POST /mcp tools/list");
        let mcp_val: Value = serde_json::from_slice(&mcp_bytes).unwrap();
        assert_eq!(mcp_val["id"], 7);
        assert_eq!(mcp_val["result"]["tools"].as_array().unwrap().len(), 6);

        // 4. POST /mcp Streamable HTTP notification -> 202 Accepted empty body
        let mcp_notif = json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized"
        })
        .to_string();
        let notif_bytes = http_client_exchange(
            &addr_str,
            "POST",
            "/mcp",
            mcp_notif.as_bytes(),
            Duration::from_secs(2),
        )
        .await
        .expect("POST /mcp notification");
        assert!(notif_bytes.is_empty());

        state.request_shutdown();
        let _ = server_task.await;
    }

    #[tokio::test]
    async fn v5_ipc_commands_mode_pace_voice_call_and_instant_routing() {
        let (state, _rx) = build_test_state("127.0.0.1:0".to_string());

        // 1. SetMode persists in ConfigStore and updates PhysicsEngine (Burst instead of removed Team)
        match dispatch_ipc_command(
            &state,
            IpcCommand::SetMode {
                mode: OperatingMode::Burst,
            },
        )
        .await
        {
            IpcResponse::ModeChanged { mode } => assert_eq!(mode, OperatingMode::Burst),
            other => panic!("Expected ModeChanged, got {other:?}"),
        }
        assert_eq!(state.config.mode(), OperatingMode::Burst);
        assert_eq!(
            state.physics.lock().unwrap().mode(),
            OperatingMode::Burst
        );

        // 2. SetPace persists in ConfigStore and returns PaceChanged
        match dispatch_ipc_command(
            &state,
            IpcCommand::SetPace {
                pace: PaceMode::Smooth,
            },
        )
        .await
        {
            IpcResponse::PaceChanged { pace } => assert_eq!(pace, PaceMode::Smooth),
            other => panic!("Expected PaceChanged, got {other:?}"),
        }
        assert_eq!(state.config.pace(), PaceMode::Smooth);

        // 3. QuickTasks: List, Add, Remove
        match dispatch_ipc_command(&state, IpcCommand::ListQuickTasks).await {
            IpcResponse::QuickTasks { tasks } => assert_eq!(tasks.len(), 3),
            other => panic!("Expected QuickTasks, got {other:?}"),
        }
        match dispatch_ipc_command(
            &state,
            IpcCommand::AddCustomTask(crate::protocol::QuickTask {
                id: "docs-rs".to_string(),
                title: "Docs.rs".to_string(),
                subtitle: "Search Rust docs".to_string(),
                icon: "custom".to_string(),
                url: Some("https://docs.rs/releases/search?query={query}".to_string()),
                prompt_template: None,
                app_name: Some("chrome".to_string()),
                builtin: false,
            }),
        )
        .await
        {
            IpcResponse::QuickTasks { tasks } => assert_eq!(tasks.len(), 4),
            other => panic!("Expected QuickTasks with 4 items, got {other:?}"),
        }
        match dispatch_ipc_command(
            &state,
            IpcCommand::RemoveCustomTask {
                id: "docs-rs".to_string(),
            },
        )
        .await
        {
            IpcResponse::QuickTasks { tasks } => assert_eq!(tasks.len(), 3),
            other => panic!("Expected QuickTasks with 3 items, got {other:?}"),
        }

        // 4. SubmitPrompt with quick_task_id="youtube" executes instantly locally (0 tokens)
        match dispatch_ipc_command(
            &state,
            IpcCommand::SubmitPrompt(PromptSubmitRequest {
                text: "lofi beats".to_string(),
                mode: Some(OperatingMode::Skydive),
                quick_task_id: Some("youtube".to_string()),
                from_voice: false,
            }),
        )
        .await
        {
            IpcResponse::PromptSubmitted(res) => {
                assert!(res.ok);
                assert!(res.handled_instantly);
                assert_eq!(res.route, PromptRouteKind::InstantLocal);
            }
            other => panic!("Expected PromptSubmitted instant YouTube, got {other:?}"),
        }

        // 5. Seed cached UIA element and verify "where is Play" routes to Annotate
        *state.cached_uia.lock().unwrap() = vec![UiElement {
            id: 42,
            name: "Play".to_string(),
            control_type: "Button".to_string(),
            automation_id: "play-btn".to_string(),
            value: None,
            norm_x: 500,
            norm_y: 420,
            rect: ScreenRect {
                left: 920,
                top: 430,
                right: 1000,
                bottom: 478,
            },
            is_enabled: true,
            is_focused: false,
            window_title: "Player".to_string(),
        }];
        *state.cached_uia_meta.lock().unwrap() = Some((Instant::now(), 0));
        match dispatch_ipc_command(
            &state,
            IpcCommand::SubmitPrompt(PromptSubmitRequest {
                text: "where is Play".to_string(),
                mode: Some(OperatingMode::Skydive),
                quick_task_id: None,
                from_voice: true,
            }),
        )
        .await
        {
            IpcResponse::PromptSubmitted(res) => {
                assert!(res.ok);
                assert!(res.handled_instantly);
                assert_eq!(res.route, PromptRouteKind::Annotate);
            }
            other => panic!("Expected Annotate route, got {other:?}"),
        }

        // 6. Complex prompt sets thinking_shimmer and queues in pending_prompts
        match dispatch_ipc_command(
            &state,
            IpcCommand::SubmitPrompt(PromptSubmitRequest {
                text: "compare the pricing tables across the three open tabs".to_string(),
                mode: Some(OperatingMode::Burst),
                quick_task_id: None,
                from_voice: true,
            }),
        )
        .await
        {
            IpcResponse::PromptSubmitted(res) => {
                assert!(res.ok);
                assert!(!res.handled_instantly);
                assert_eq!(res.route, PromptRouteKind::QueuedForBrain);
                assert!(res.queued_prompt_id.is_some());
            }
            other => panic!("Expected QueuedForBrain, got {other:?}"),
        }
        assert!(state.physics.lock().unwrap().thinking_shimmer());
        assert_eq!(state.peek_pending_prompts().len(), 1);
        assert_eq!(state.drain_pending_prompts().len(), 1);
        assert!(state.peek_pending_prompts().is_empty());

        // 7. Multilingual stop command clears thinking_shimmer & docks immediately
        match dispatch_ipc_command(
            &state,
            IpcCommand::SubmitPrompt(PromptSubmitRequest {
                text: "ruk jao".to_string(),
                mode: None,
                quick_task_id: None,
                from_voice: true,
            }),
        )
        .await
        {
            IpcResponse::PromptSubmitted(res) => {
                assert!(res.ok);
                assert!(res.handled_instantly);
                assert_eq!(res.route, PromptRouteKind::EmergencyStop);
            }
            other => panic!("Expected EmergencyStop, got {other:?}"),
        }
        assert!(!state.physics.lock().unwrap().thinking_shimmer());

        // 8. Live Voice Call toggles ON -> Muted -> Unmuted -> OFF cleanly
        assert!(!state.voice.is_call_active());
        match dispatch_ipc_command(&state, IpcCommand::ToggleVoiceCall).await {
            IpcResponse::Voice { state: v_state, .. } => {
                assert!(v_state.is_call_open());
                assert!(v_state.is_listening());
            }
            other => panic!("Expected Voice call listening, got {other:?}"),
        }
        match dispatch_ipc_command(&state, IpcCommand::ToggleVoiceMute).await {
            IpcResponse::Voice { state: v_state, .. } => {
                assert!(v_state.is_call_open());
                assert!(v_state.is_muted());
            }
            other => panic!("Expected Voice call muted, got {other:?}"),
        }
        match dispatch_ipc_command(&state, IpcCommand::SetVoiceCall { active: false }).await {
            IpcResponse::Voice { state: v_state, .. } => {
                assert!(!v_state.is_call_open());
            }
            other => panic!("Expected Voice call closed, got {other:?}"),
        }

        // 9. ToggleVoice (single-shot PTT) also works cleanly
        match dispatch_ipc_command(&state, IpcCommand::ToggleVoice).await {
            IpcResponse::Voice {
                state: v_state,
                voice_enabled,
            } => {
                assert!(voice_enabled);
                assert!(v_state.is_listening());
            }
            other => panic!("Expected Voice listening, got {other:?}"),
        }

        state.request_shutdown();
    }
}

