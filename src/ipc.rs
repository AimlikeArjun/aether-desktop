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

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;

use crate::fl_studio::FlStudioEngine;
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
    LaneRunResult, ObserveRequest, PaceMode, SwarmAction, SwarmRunRequest, SwarmRunResult,
    AETHER_VERSION, MAX_CURSORS,
};

/// Default loopback-only IPC & Streamable HTTP MCP address (`127.0.0.1:47821`).
pub const LOCAL_IPC_ADDR: &str = "127.0.0.1:47821";

/// Maximum concurrent cursor lanes accepted in a single swarm wave (`1..=8`).
pub const MAX_SWARM_LANES: usize = 8;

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
        let (active_cursors, has_active_motion, pace, cursors) = {
            let eng = self.physics.lock().unwrap_or_else(|e| e.into_inner());
            (
                eng.active_cursor_count(),
                eng.has_active_motion(),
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

    /// Execute an immediate `<1ms` emergency stop: trip kill switch, release held input modifiers,
    /// snap all cursors back to the right-side dock, and hide the fullscreen overlay.
    pub fn emergency_stop(&self, reason: &str) {
        self.kill_switch.trip();
        self.arbiter.release_all_modifiers_sync();
        {
            let mut eng = self.physics.lock().unwrap_or_else(|e| e.into_inner());
            eng.recall_all_to_dock();
        }
        self.glass.hide_overlay_now();
        self.glass.wake();
        self.memory
            .record_action(format!("stop ({reason})"), true);
    }

    /// Signal the daemon shutdown channel and stop the native Win32 glass/dock loop.
    pub fn request_shutdown(&self) {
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

impl SwarmExecutor {
    /// Execute a full [`SwarmRunRequest`] wave and return its structured [`SwarmRunResult`].
    pub async fn execute(state: &AppState, req: SwarmRunRequest) -> SwarmRunResult {
        let started = Instant::now();
        state.kill_switch.reset_for_run();

        let lanes: Vec<CursorLane> = if !req.lanes.is_empty() {
            req.lanes.iter().take(MAX_SWARM_LANES).cloned().collect()
        } else {
            req.resolved_lanes()
        };

        // Sync screen metrics, pace, and any staged Coach annotations into PhysicsEngine.
        let (screen_w, screen_h, _dpi) = state.arbiter.screen_metrics();
        {
            let mut eng = state.physics.lock().unwrap_or_else(|e| e.into_inner());
            eng.set_screen_size(screen_w, screen_h);
            eng.set_pace(req.pace);
            for mark in &req.annotations {
                eng.add_annotation(mark.clone());
            }
        }
        state.glass.wake();

        if lanes.is_empty() {
            let res = SwarmRunResult {
                ok: true,
                pace: req.pace,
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
        let pace = req.pace;
        let mut handles = Vec::with_capacity(lanes_used);

        for (lane_idx, lane) in lanes.into_iter().enumerate() {
            let physics = Arc::clone(&state.physics);
            let memory = state.memory.clone();
            let kill_switch = Arc::clone(&state.kill_switch);
            let arbiter = state.arbiter.clone();
            let observer = state.observer.clone();
            let glass = state.glass.clone();
            let fl = state.fl.clone();

            handles.push(tokio::spawn(async move {
                execute_single_lane(
                    lane_idx,
                    lane,
                    pace,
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

    /// Run a snappy visual-only 1.5s 5-cursor Higgsfield physics burst out of the right-side
    /// dock and straight back in so users can verify 120fps Liquid Glass & click-through instantly.
    pub async fn run_test_burst(state: &AppState) -> SwarmRunResult {
        let started = Instant::now();
        state.kill_switch.reset_for_run();
        let (screen_w, screen_h, _) = state.arbiter.screen_metrics();
        let names = ["Navigator", "Worker 2", "Drums", "Mixer", "Auditor"];
        let roles = [
            CursorRole::Navigator,
            CursorRole::Worker,
            CursorRole::Specialist,
            CursorRole::Specialist,
            CursorRole::Auditor,
        ];
        let targets = [
            (280.0_f32, 260.0_f32),
            (620.0_f32, 240.0_f32),
            (460.0_f32, 500.0_f32),
            (260.0_f32, 700.0_f32),
            (680.0_f32, 680.0_f32),
        ];

        {
            let mut eng = state.physics.lock().unwrap_or_else(|e| e.into_inner());
            eng.set_screen_size(screen_w, screen_h);
            eng.set_pace(PaceMode::Insane);
            for (slot, &(nx, ny)) in targets.iter().enumerate() {
                let (px, py) = norm_to_px(nx, ny, screen_w, screen_h);
                eng.launch_cursor(
                    slot,
                    px,
                    py,
                    roles[slot],
                    Some(names[slot]),
                    None,
                    Some("Higgsfield Test"),
                );
            }
        }
        state.glass.wake();

        let killed = sleep_with_kill_check(260, &state.kill_switch).await;
        if !killed {
            // Emit synchronized visual shockwaves + second glide hop
            {
                let mut eng = state.physics.lock().unwrap_or_else(|e| e.into_inner());
                for (slot, &(nx, ny)) in targets.iter().enumerate() {
                    let (px, py) = norm_to_px(nx, ny, screen_w, screen_h);
                    eng.trigger_click(slot, Some((px, py)), Some("Pulse"));
                }
            }
            state.glass.wake();

            let killed2 = sleep_with_kill_check(260, &state.kill_switch).await;
            if !killed2 {
                {
                    let mut eng = state.physics.lock().unwrap_or_else(|e| e.into_inner());
                    for (slot, &(nx, ny)) in targets.iter().enumerate() {
                        let (px, py) = norm_to_px(
                            (nx + 120.0).min(880.0),
                            (ny - 60.0).max(120.0),
                            screen_w,
                            screen_h,
                        );
                        eng.move_cursor_to(slot, px, py, Some("Glide"));
                    }
                }
                state.glass.wake();
                let _ = sleep_with_kill_check(340, &state.kill_switch).await;
            }
        }

        {
            let mut eng = state.physics.lock().unwrap_or_else(|e| e.into_inner());
            eng.recall_all_to_dock();
        }
        state.glass.wake();

        let was_killed = state.kill_switch.is_tripped();
        SwarmRunResult {
            ok: !was_killed,
            pace: PaceMode::Insane,
            lanes_used: targets.len(),
            total_actions_executed: targets.len() * 2,
            elapsed_ms: started.elapsed().as_millis() as u64,
            killed_by_user: was_killed,
            lane_results: targets
                .iter()
                .enumerate()
                .map(|(slot, _)| LaneRunResult {
                    slot,
                    name: names[slot].to_string(),
                    role: roles[slot],
                    actions_completed: 2,
                    actions_total: 2,
                    ok: !was_killed,
                    logs: vec!["Visual burst complete".to_string()],
                    error: None,
                })
                .collect(),
            fl_beat_results: Vec::new(),
            error: None,
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn execute_single_lane(
    lane_idx: usize,
    lane: CursorLane,
    pace: PaceMode,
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
    let visual_slot = reported_slot % MAX_CURSORS;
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
        {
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
        }
        *launched = true;
        glass.wake();
        (pace.launch_duration_s() * 1000.0).round() as u64
    } else {
        {
            let mut eng = physics.lock().unwrap_or_else(|e| e.into_inner());
            eng.move_cursor_to(visual_slot, px, py, Some(caption));
        }
        glass.wake();
        pace.move_settle_ms()
    };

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
            match state.observer.observe(&req, &state.memory, Some(fl_status)) {
                Ok(obs) => IpcResponse::Observe(Box::new(obs)),
                Err(err) => IpcResponse::Error {
                    code: "OBSERVE_FAILED".to_string(),
                    message: err,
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
            {
                let mut eng = state.physics.lock().unwrap_or_else(|e| e.into_inner());
                eng.set_pace(pace);
            }
            IpcResponse::Ack {
                message: format!("Pace set to {pace:?}"),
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
            state.request_shutdown();
            IpcResponse::Ack {
                message: "Aether daemon shutting down".to_string(),
            }
        }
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

    loop {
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
                        tokio::spawn(async move {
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

/// Query `GET /health` on the local Aether daemon (`127.0.0.1:47821`).
pub async fn ipc_client_health() -> Result<DaemonStatus, String> {
    let addr = ipc_addr();
    let body = http_client_exchange(&addr, "GET", "/health", &[], Duration::from_secs(2)).await?;
    serde_json::from_slice::<DaemonStatus>(&body)
        .map_err(|e| format!("Failed parsing /health JSON from {addr}: {e}"))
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
    use crate::physics::PhysicsEngine;

    fn build_test_state(bind_addr: String) -> (Arc<AppState>, watch::Receiver<bool>) {
        let kill_switch = KillSwitch::new();
        let arbiter = PhysicalInputArbiter::new(Arc::clone(&kill_switch));
        let observer = DesktopObserver::new();
        let memory = SessionMemory::new();
        let fl = FlStudioEngine::new();
        let physics = PhysicsEngine::shared(1920, 1080, PaceMode::Insane);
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
            pace: PaceMode::Insane,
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
}

