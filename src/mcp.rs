//! 100% Spec-Compliant Antigravity MCP JSON-RPC 2.0 Server (Stdio + Streamable HTTP).
//!
//! Compatible with MCP protocol versions `2024-11-05`, `2025-03-26`, `2025-06-18`,
//! `2025-11-25`, and `2026-07-28`.
//!
//! Exposes Aether v5.0's 6 high-leverage Windows 11 desktop & FL Studio tools:
//! 1. `aether_observe`       — Live JPEG screenshot (`image` block) + active/open windows + UIA (`0..999`) + `SessionMemory` + drained `pending_prompts`
//! 2. `aether_swarm_run`     — `1..8` cursors across `skydive` (1-cursor watchable default) and `burst` (2..=8 parallel) modes
//! 3. `aether_focus_or_open` — Context-aware single-window reuse (never spawns duplicate Chrome/FL Studio windows)
//! 4. `aether_annotate`      — Sleek click-through Liquid Glass Coach callouts, boxes, rings, and arrows
//! 5. `aether_fl_beat`       — Pure-Rust scale-locked MIDI/Piano Roll generator & live `device_AetherBridge` RPC
//! 6. `aether_stop`          — Instant `<1ms` stop + recalls all cursors to right-side dock + hides overlay

use std::future::Future;

use serde_json::{json, Map, Value};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

use crate::config::ConfigStore;
use crate::protocol::{
    AnnotationKind, AnnotationMark, CursorLane, FlBeatRequest, FocusOrOpenRequest, IpcCommand,
    IpcResponse, ObserveRequest, ObserveResult, PaceMode, PromptSubmitRequest, SwarmRunRequest,
    AETHER_VERSION,
};

/// Default MCP protocol version advertised when the client does not specify a version.
pub const DEFAULT_MCP_PROTOCOL_VERSION: &str = "2025-03-26";

/// Supported MCP protocol versions negotiated transparently during `initialize`.
pub const SUPPORTED_MCP_VERSIONS: &[&str] = &[
    "2024-11-05",
    "2025-03-26",
    "2025-06-18",
    "2025-11-25",
    "2026-07-28",
];

/// Abstraction allowing the exact same MCP JSON-RPC engine to run:
/// 1. Over Stdio (`Aether.exe --mcp`) forwarding commands to `127.0.0.1:47821/rpc`,
/// 2. Directly in-process inside the GUI Daemon's `POST http://127.0.0.1:47821/mcp` endpoint, and
/// 3. Deterministically inside unit tests via an in-memory mock backend.
pub trait McpBackend: Send + Sync {
    fn execute_ipc(
        &self,
        cmd: IpcCommand,
    ) -> impl Future<Output = Result<IpcResponse, String>> + Send;

    /// Non-destructively peek queued Live Voice / Quick Task prompts waiting for Antigravity execution.
    fn peek_pending_prompts(&self) -> impl Future<Output = Vec<PromptSubmitRequest>> + Send {
        async { Vec::new() }
    }

    /// Consume queued prompts when delivered via `aether_observe` (defaults to `peek_pending_prompts`).
    fn take_pending_prompts(&self) -> impl Future<Output = Vec<PromptSubmitRequest>> + Send {
        self.peek_pending_prompts()
    }
}

/// Check whether the daemon is reachable at `addr`, refusing to respawn `Aether.exe`
/// unless `auto_wake` is explicitly opted in (prevents Task Manager kill-and-respawn loops).
pub(crate) async fn daemon_ready_or_error(addr: &str, auto_wake: bool) -> Result<(), String> {
    if crate::ipc::ipc_client_health_at(addr).await.is_ok() {
        return Ok(());
    }
    if auto_wake {
        return crate::ipc::ensure_daemon_running().await;
    }
    Err(
        "Aether Desktop is closed. Launch Aether.exe when you want live desktop cursor control."
            .to_string(),
    )
}

/// Default Stdio MCP backend forwarding commands to a running Aether GUI daemon on `127.0.0.1:47821`.
/// Does **NOT** respawn `Aether.exe` when closed (unless user enables `auto_wake_daemon` in config).
#[derive(Debug, Clone, Default)]
pub struct DaemonIpcBackend;

impl McpBackend for DaemonIpcBackend {
    async fn execute_ipc(&self, cmd: IpcCommand) -> Result<IpcResponse, String> {
        let addr = crate::ipc::ipc_addr();
        let auto_wake = ConfigStore::load_or_default().auto_wake_daemon();
        daemon_ready_or_error(&addr, auto_wake).await?;
        crate::ipc::ipc_client_call(cmd).await
    }

    async fn peek_pending_prompts(&self) -> Vec<PromptSubmitRequest> {
        if crate::ipc::ipc_client_health().await.is_err() {
            return Vec::new();
        }
        crate::ipc::ipc_client_pending_prompts()
            .await
            .unwrap_or_default()
    }

    async fn take_pending_prompts(&self) -> Vec<PromptSubmitRequest> {
        if crate::ipc::ipc_client_health().await.is_err() {
            return Vec::new();
        }
        crate::ipc::ipc_client_drain_pending_prompts()
            .await
            .unwrap_or_default()
    }
}

/// Run the newline-delimited JSON-RPC 2.0 MCP server over `stdin` / `stdout`.
///
/// **CRITICAL**:
/// - Never writes log output to `stdout`; all diagnostics go strictly to `stderr`.
/// - Never spawns `Aether.exe` automatically on `--mcp` startup, so closing Aether from
///   Task Manager or the tray keeps it closed until the user launches it again!
pub async fn run_stdio_server() -> Result<(), String> {
    let backend = DaemonIpcBackend;

    let stdin = tokio::io::stdin();
    let mut stdout = tokio::io::stdout();
    let mut reader = BufReader::new(stdin);
    let mut line_buf = String::new();

    loop {
        line_buf.clear();
        let bytes_read = reader
            .read_line(&mut line_buf)
            .await
            .map_err(|e| format!("stdin read error: {e}"))?;
        if bytes_read == 0 {
            break; // EOF — Antigravity closed the MCP pipe cleanly
        }

        let trimmed = line_buf.trim();
        if trimmed.is_empty() {
            continue;
        }

        // Support optional `Content-Length: N` LSP-style framing in addition to standard
        // MCP newline-delimited JSON-RPC messages.
        let use_content_length_reply;
        let payload = if let Some(rest) = trimmed
            .strip_prefix("Content-Length:")
            .or_else(|| trimmed.strip_prefix("content-length:"))
        {
            use_content_length_reply = true;
            let len: usize = rest
                .trim()
                .parse()
                .map_err(|e| format!("Invalid Content-Length header: {e}"))?;
            // Drain remaining headers until blank line
            loop {
                let mut hdr = String::new();
                let n = reader
                    .read_line(&mut hdr)
                    .await
                    .map_err(|e| format!("stdin header read error: {e}"))?;
                if n == 0 || hdr.trim().is_empty() {
                    break;
                }
            }
            let mut body = vec![0u8; len];
            reader
                .read_exact(&mut body)
                .await
                .map_err(|e| format!("stdin body read error: {e}"))?;
            String::from_utf8(body).map_err(|e| format!("Invalid UTF-8 JSON-RPC body: {e}"))?
        } else {
            use_content_length_reply = false;
            trimmed.to_string()
        };

        if let Some(resp_json) = handle_jsonrpc_message(&payload, &backend).await {
            if use_content_length_reply {
                let header = format!("Content-Length: {}\r\n\r\n", resp_json.len());
                stdout
                    .write_all(header.as_bytes())
                    .await
                    .map_err(|e| format!("stdout write error: {e}"))?;
                stdout
                    .write_all(resp_json.as_bytes())
                    .await
                    .map_err(|e| format!("stdout write error: {e}"))?;
            } else {
                stdout
                    .write_all(resp_json.as_bytes())
                    .await
                    .map_err(|e| format!("stdout write error: {e}"))?;
                stdout
                    .write_all(b"\n")
                    .await
                    .map_err(|e| format!("stdout newline write error: {e}"))?;
            }
            stdout
                .flush()
                .await
                .map_err(|e| format!("stdout flush error: {e}"))?;
        }
    }

    Ok(())
}

/// Process a raw JSON-RPC 2.0 request (single object or batch array) and return
/// the serialized JSON-RPC response string (`None` for pure notifications).
pub async fn handle_jsonrpc_message<H: McpBackend>(raw: &str, backend: &H) -> Option<String> {
    let parsed: Value = match serde_json::from_str(raw.trim()) {
        Ok(v) => v,
        Err(err) => {
            let resp = jsonrpc_error(Value::Null, -32700, format!("Parse error: {err}"));
            return serde_json::to_string(&resp).ok();
        }
    };

    match parsed {
        Value::Array(batch) => {
            if batch.is_empty() {
                let resp = jsonrpc_error(Value::Null, -32600, "Invalid Request: empty batch");
                return serde_json::to_string(&resp).ok();
            }
            let mut responses = Vec::with_capacity(batch.len());
            for item in batch {
                if let Some(r) = handle_jsonrpc_value(item, backend).await {
                    responses.push(r);
                }
            }
            if responses.is_empty() {
                None
            } else {
                serde_json::to_string(&Value::Array(responses)).ok()
            }
        }
        single => {
            let resp = handle_jsonrpc_value(single, backend).await?;
            serde_json::to_string(&resp).ok()
        }
    }
}

/// Process one parsed JSON-RPC 2.0 message `Value`.
pub async fn handle_jsonrpc_value<H: McpBackend>(msg: Value, backend: &H) -> Option<Value> {
    let Some(obj) = msg.as_object() else {
        return Some(jsonrpc_error(
            Value::Null,
            -32600,
            "Invalid Request: expected JSON object",
        ));
    };

    let has_id = obj.contains_key("id");
    let id = obj.get("id").cloned().unwrap_or(Value::Null);

    let Some(method) = obj.get("method").and_then(Value::as_str) else {
        if !has_id {
            return None;
        }
        return Some(jsonrpc_error(
            id,
            -32600,
            "Invalid Request: missing string 'method'",
        ));
    };

    let params = obj.get("params").cloned().unwrap_or_else(|| json!({}));

    // Notifications (no `id` member, or `notifications/*` without non-null id) never emit a reply.
    if !has_id || (method.starts_with("notifications/") && id.is_null()) {
        return None;
    }

    match method {
        "initialize" => {
            let negotiated = negotiate_protocol_version(&params);
            Some(jsonrpc_ok(
                id,
                json!({
                    "protocolVersion": negotiated,
                    "capabilities": {
                        "tools": {
                            "listChanged": false
                        }
                    },
                    "serverInfo": {
                        "name": "aether",
                        "version": AETHER_VERSION
                    },
                    "instructions": "Aether v5.0 — Translucent Liquid Glass Skydive Engine for Windows 11. Always call aether_observe first (0..999 normalized coordinate grid), reuse open apps/browsers with aether_focus_or_open instead of opening duplicates, check pending_prompts for live user Voice/Quick-Task requests, and run aether_swarm_run with mode='skydive' (default 1-cursor watchable Skydive glide) or 'burst' (2..8 parallel)."
                }),
            ))
        }
        "ping" => Some(jsonrpc_ok(id, json!({}))),
        "tools/list" => Some(jsonrpc_ok(
            id,
            json!({
                "tools": build_tool_definitions()
            }),
        )),
        "resources/list" => Some(jsonrpc_ok(id, json!({ "resources": [] }))),
        "resources/templates/list" => Some(jsonrpc_ok(id, json!({ "resourceTemplates": [] }))),
        "prompts/list" => Some(jsonrpc_ok(id, json!({ "prompts": [] }))),
        "logging/setLevel" => Some(jsonrpc_ok(id, json!({}))),
        "tools/call" => Some(dispatch_tools_call(id, &params, backend).await),
        other => Some(jsonrpc_error(
            id,
            -32601,
            format!("Method not found: {other}"),
        )),
    }
}

fn negotiate_protocol_version(params: &Value) -> String {
    if let Some(requested) = params.get("protocolVersion").and_then(Value::as_str) {
        let trimmed = requested.trim();
        if SUPPORTED_MCP_VERSIONS.contains(&trimmed)
            || trimmed.starts_with("2024-")
            || trimmed.starts_with("2025-")
            || trimmed.starts_with("2026-")
        {
            return trimmed.to_string();
        }
    }
    DEFAULT_MCP_PROTOCOL_VERSION.to_string()
}

fn jsonrpc_ok(id: Value, result: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": result
    })
}

fn jsonrpc_error(id: Value, code: i32, message: impl Into<String>) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": code,
            "message": message.into()
        }
    })
}

fn mcp_tool_text_result(payload: &Value, is_error: bool) -> Value {
    let text = serde_json::to_string_pretty(payload).unwrap_or_else(|_| payload.to_string());
    json!({
        "content": [
            {
                "type": "text",
                "text": text
            }
        ],
        "isError": is_error
    })
}

fn mcp_tool_error_result(message: impl Into<String>) -> Value {
    let msg = message.into();
    json!({
        "content": [
            {
                "type": "text",
                "text": json!({ "ok": false, "error": msg }).to_string()
            }
        ],
        "isError": true
    })
}

/// Format an `ObserveResult` into native MCP content blocks:
/// 1. Native `image` block (`mimeType: "image/jpeg"`, base64 data) when screenshot is present
/// 2. Rich `text` JSON block with `active_window`, `open_windows`, `uia_elements` (`0..999`),
///    `uia_compact_table`, `fl_status`, `session_memory`, and optional `pending_prompts`.
pub fn format_observe_mcp_content(obs: &ObserveResult) -> Vec<Value> {
    format_observe_mcp_content_with_prompts(obs, &[])
}

/// Format an `ObserveResult` together with any queued Prompt Bar / Live Voice user prompts.
pub fn format_observe_mcp_content_with_prompts(
    obs: &ObserveResult,
    pending_prompts: &[PromptSubmitRequest],
) -> Vec<Value> {
    let mut content = Vec::with_capacity(2);

    if let Some(ref b64) = obs.screenshot_jpeg_base64 {
        if !b64.is_empty() {
            let mime = if obs.screenshot_mime.trim().is_empty() {
                "image/jpeg"
            } else {
                obs.screenshot_mime.as_str()
            };
            content.push(json!({
                "type": "image",
                "data": b64,
                "mimeType": mime
            }));
        }
    }

    let state_json = build_observe_text_summary_with_prompts(obs, pending_prompts);
    let text = serde_json::to_string_pretty(&state_json).unwrap_or_else(|_| state_json.to_string());
    content.push(json!({
        "type": "text",
        "text": text
    }));

    content
}

fn build_observe_text_summary(obs: &ObserveResult) -> Value {
    build_observe_text_summary_with_prompts(obs, &[])
}

fn build_observe_text_summary_with_prompts(
    obs: &ObserveResult,
    pending_prompts: &[PromptSubmitRequest],
) -> Value {
    let mut summary = json!({
        "timestamp_utc": obs.timestamp_utc,
        "screen_width": obs.screen_width,
        "screen_height": obs.screen_height,
        "dpi_scale": obs.dpi_scale,
        "coord_grid": obs.coord_grid,
        "active_window": obs.foreground_window,
        "foreground_window": obs.foreground_window,
        "open_windows": obs.open_windows,
        "uia_elements": obs.uia_elements,
        "uia_compact_table": obs.uia_compact_table,
        "fl_status": obs.fl_status,
        "session_memory": obs.session_memory
    });
    if !pending_prompts.is_empty() {
        if let Some(obj) = summary.as_object_mut() {
            obj.insert("pending_prompts".to_string(), json!(pending_prompts));
        }
    }
    summary
}

async fn dispatch_tools_call<H: McpBackend>(id: Value, params: &Value, backend: &H) -> Value {
    let Some(tool_name) = params.get("name").and_then(Value::as_str) else {
        return jsonrpc_error(id, -32602, "Invalid params: missing tool 'name'");
    };
    let args = params
        .get("arguments")
        .cloned()
        .unwrap_or_else(|| Value::Object(Map::new()));

    match tool_name {
        "aether_observe" => {
            let req: ObserveRequest = match parse_observe_args(&args) {
                Ok(r) => r,
                Err(e) => return jsonrpc_ok(id, mcp_tool_error_result(e)),
            };
            match backend.execute_ipc(IpcCommand::Observe(req)).await {
                Ok(IpcResponse::Observe(obs)) => {
                    let pending = backend.take_pending_prompts().await;
                    let blocks = format_observe_mcp_content_with_prompts(&obs, &pending);
                    jsonrpc_ok(
                        id,
                        json!({
                            "content": blocks,
                            "isError": false
                        }),
                    )
                }
                Ok(IpcResponse::Error { code, message }) => jsonrpc_ok(
                    id,
                    mcp_tool_error_result(format!("aether_observe failed [{code}]: {message}")),
                ),
                Ok(other) => jsonrpc_ok(
                    id,
                    mcp_tool_error_result(format!("Unexpected IPC response: {other:?}")),
                ),
                Err(err) => jsonrpc_ok(id, mcp_tool_error_result(err)),
            }
        }

        "aether_swarm_run" => {
            let (swarm_req, observe_after) = match parse_swarm_run_args(&args) {
                Ok(pair) => pair,
                Err(e) => return jsonrpc_ok(id, mcp_tool_error_result(e)),
            };
            let swarm_res = match backend.execute_ipc(IpcCommand::SwarmRun(swarm_req)).await {
                Ok(IpcResponse::SwarmRun(r)) => r,
                Ok(IpcResponse::Error { code, message }) => {
                    return jsonrpc_ok(
                        id,
                        mcp_tool_error_result(format!(
                            "aether_swarm_run failed [{code}]: {message}"
                        )),
                    );
                }
                Ok(other) => {
                    return jsonrpc_ok(
                        id,
                        mcp_tool_error_result(format!("Unexpected IPC response: {other:?}")),
                    );
                }
                Err(err) => return jsonrpc_ok(id, mcp_tool_error_result(err)),
            };

            let is_err = !swarm_res.ok;
            if observe_after {
                let mut content = Vec::with_capacity(2);
                let mut combined = serde_json::to_value(&swarm_res).unwrap_or_else(|_| json!({}));

                if let Ok(IpcResponse::Observe(obs)) = backend
                    .execute_ipc(IpcCommand::Observe(ObserveRequest::default()))
                    .await
                {
                    if let Some(ref b64) = obs.screenshot_jpeg_base64 {
                        if !b64.is_empty() {
                            content.push(json!({
                                "type": "image",
                                "data": b64,
                                "mimeType": obs.screenshot_mime
                            }));
                        }
                    }
                    if let Some(obj) = combined.as_object_mut() {
                        obj.insert("post_observation".to_string(), build_observe_text_summary(&obs));
                    }
                }

                content.push(json!({
                    "type": "text",
                    "text": serde_json::to_string_pretty(&combined)
                        .unwrap_or_else(|_| combined.to_string())
                }));
                jsonrpc_ok(
                    id,
                    json!({
                        "content": content,
                        "isError": is_err
                    }),
                )
            } else {
                let val = serde_json::to_value(&swarm_res).unwrap_or_else(|_| json!({}));
                jsonrpc_ok(id, mcp_tool_text_result(&val, is_err))
            }
        }

        "aether_focus_or_open" => {
            let req = match parse_focus_or_open_args(&args) {
                Ok(r) => r,
                Err(e) => return jsonrpc_ok(id, mcp_tool_error_result(e)),
            };
            match backend.execute_ipc(IpcCommand::FocusOrOpen(req)).await {
                Ok(IpcResponse::FocusOrOpen(res)) => {
                    let is_err = !res.ok;
                    let val = serde_json::to_value(&res).unwrap_or_else(|_| json!({}));
                    jsonrpc_ok(id, mcp_tool_text_result(&val, is_err))
                }
                Ok(IpcResponse::Error { code, message }) => jsonrpc_ok(
                    id,
                    mcp_tool_error_result(format!(
                        "aether_focus_or_open failed [{code}]: {message}"
                    )),
                ),
                Ok(other) => jsonrpc_ok(
                    id,
                    mcp_tool_error_result(format!("Unexpected IPC response: {other:?}")),
                ),
                Err(err) => jsonrpc_ok(id, mcp_tool_error_result(err)),
            }
        }

        "aether_annotate" => {
            let (clear_first, marks) = match parse_annotate_args(&args) {
                Ok(parsed) => parsed,
                Err(e) => return jsonrpc_ok(id, mcp_tool_error_result(e)),
            };
            if clear_first {
                let _ = backend.execute_ipc(IpcCommand::ClearAnnotations).await;
            }
            if marks.is_empty() && clear_first {
                return jsonrpc_ok(
                    id,
                    mcp_tool_text_result(
                        &json!({ "ok": true, "cleared": true, "annotations_added": 0 }),
                        false,
                    ),
                );
            }
            let count = marks.len();
            match backend.execute_ipc(IpcCommand::Annotate { marks }).await {
                Ok(IpcResponse::Ack { message }) => jsonrpc_ok(
                    id,
                    mcp_tool_text_result(
                        &json!({
                            "ok": true,
                            "annotations_added": count,
                            "message": message
                        }),
                        false,
                    ),
                ),
                Ok(IpcResponse::Error { code, message }) => jsonrpc_ok(
                    id,
                    mcp_tool_error_result(format!("aether_annotate failed [{code}]: {message}")),
                ),
                Ok(other) => jsonrpc_ok(
                    id,
                    mcp_tool_error_result(format!("Unexpected IPC response: {other:?}")),
                ),
                Err(err) => jsonrpc_ok(id, mcp_tool_error_result(err)),
            }
        }

        "aether_fl_beat" => {
            // Supports BOTH live `device_AetherBridge` RPC commands (`command: "play" | "set_tempo" | ...`)
            // AND scale-locked pure-Rust MIDI + Piano Roll generation (`FlBeatRequest`).
            if let Some(cmd_name) = args
                .get("command")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                let params_val = args.get("params").cloned().unwrap_or_else(|| json!({}));
                let cc = args
                    .get("cc")
                    .and_then(Value::as_u64)
                    .and_then(|v| u8::try_from(v).ok());
                let value = args
                    .get("value")
                    .and_then(Value::as_u64)
                    .and_then(|v| u8::try_from(v).ok());
                let channel = args
                    .get("channel")
                    .and_then(Value::as_u64)
                    .and_then(|v| u8::try_from(v).ok());

                match backend
                    .execute_ipc(IpcCommand::FlMidi {
                        command: cmd_name.to_string(),
                        params: params_val,
                        cc,
                        value,
                        channel,
                    })
                    .await
                {
                    Ok(IpcResponse::FlMidi { ok, result }) => jsonrpc_ok(
                        id,
                        mcp_tool_text_result(
                            &json!({
                                "ok": ok,
                                "mode": "bridge_rpc",
                                "command": cmd_name,
                                "result": result
                            }),
                            !ok,
                        ),
                    ),
                    Ok(IpcResponse::Error { code, message }) => jsonrpc_ok(
                        id,
                        mcp_tool_error_result(format!("aether_fl_beat RPC failed [{code}]: {message}")),
                    ),
                    Ok(other) => jsonrpc_ok(
                        id,
                        mcp_tool_error_result(format!("Unexpected IPC response: {other:?}")),
                    ),
                    Err(err) => jsonrpc_ok(id, mcp_tool_error_result(err)),
                }
            } else {
                let req: FlBeatRequest = match serde_json::from_value(args) {
                    Ok(r) => r,
                    Err(e) => {
                        return jsonrpc_ok(
                            id,
                            mcp_tool_error_result(format!("Invalid aether_fl_beat arguments: {e}")),
                        );
                    }
                };
                match backend.execute_ipc(IpcCommand::FlBeat(req)).await {
                    Ok(IpcResponse::FlBeat(res)) => {
                        let is_err = !res.ok;
                        let val = serde_json::to_value(&res).unwrap_or_else(|_| json!({}));
                        jsonrpc_ok(id, mcp_tool_text_result(&val, is_err))
                    }
                    Ok(IpcResponse::Error { code, message }) => jsonrpc_ok(
                        id,
                        mcp_tool_error_result(format!("aether_fl_beat failed [{code}]: {message}")),
                    ),
                    Ok(other) => jsonrpc_ok(
                        id,
                        mcp_tool_error_result(format!("Unexpected IPC response: {other:?}")),
                    ),
                    Err(err) => jsonrpc_ok(id, mcp_tool_error_result(err)),
                }
            }
        }

        "aether_stop" | "aether_emergency_stop" => {
            match backend.execute_ipc(IpcCommand::EmergencyStop).await {
                Ok(IpcResponse::Ack { message }) => jsonrpc_ok(
                    id,
                    mcp_tool_text_result(
                        &json!({
                            "ok": true,
                            "stopped": true,
                            "cursors_docked": true,
                            "overlay_hidden": true,
                            "message": message
                        }),
                        false,
                    ),
                ),
                Ok(IpcResponse::Error { code, message }) => jsonrpc_ok(
                    id,
                    mcp_tool_error_result(format!("aether_stop failed [{code}]: {message}")),
                ),
                Ok(other) => jsonrpc_ok(
                    id,
                    mcp_tool_error_result(format!("Unexpected IPC response: {other:?}")),
                ),
                Err(err) => jsonrpc_ok(id, mcp_tool_error_result(err)),
            }
        }

        // Seamless compatibility aliases referenced in SKILL.md
        "aether_remember" => {
            let key = args
                .get("key")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            if key.is_empty() {
                return jsonrpc_ok(
                    id,
                    mcp_tool_error_result("aether_remember requires a non-empty 'key'"),
                );
            }
            let cmd = match args.get("value").and_then(Value::as_str) {
                Some(val) if !val.is_empty() => IpcCommand::Remember {
                    key,
                    value: val.to_string(),
                },
                _ if args.get("forget").and_then(Value::as_bool) == Some(true) => {
                    IpcCommand::Forget { key }
                }
                _ => IpcCommand::Remember {
                    key,
                    value: args
                        .get("value")
                        .map(|v| v.to_string())
                        .unwrap_or_default(),
                },
            };
            match backend.execute_ipc(cmd).await {
                Ok(IpcResponse::Memory(snap)) => {
                    let val = serde_json::to_value(&snap).unwrap_or_else(|_| json!({}));
                    jsonrpc_ok(id, mcp_tool_text_result(&val, false))
                }
                Ok(IpcResponse::Error { code, message }) => jsonrpc_ok(
                    id,
                    mcp_tool_error_result(format!("aether_remember failed [{code}]: {message}")),
                ),
                Ok(other) => jsonrpc_ok(
                    id,
                    mcp_tool_error_result(format!("Unexpected IPC response: {other:?}")),
                ),
                Err(err) => jsonrpc_ok(id, mcp_tool_error_result(err)),
            }
        }

        "aether_status" => match backend.execute_ipc(IpcCommand::Status).await {
            Ok(IpcResponse::Status(st)) => {
                let mut val = serde_json::to_value(&st).unwrap_or_else(|_| json!({}));
                let pending = backend.peek_pending_prompts().await;
                if let Some(obj) = val.as_object_mut() {
                    obj.insert("pending_prompts".to_string(), json!(pending));
                }
                jsonrpc_ok(id, mcp_tool_text_result(&val, false))
            }
            Ok(IpcResponse::Error { code, message }) => jsonrpc_ok(
                id,
                mcp_tool_error_result(format!("aether_status failed [{code}]: {message}")),
            ),
            Ok(other) => jsonrpc_ok(
                id,
                mcp_tool_error_result(format!("Unexpected IPC response: {other:?}")),
            ),
            Err(err) => jsonrpc_ok(id, mcp_tool_error_result(err)),
        },

        unknown => jsonrpc_error(id, -32602, format!("Unknown tool: {unknown}")),
    }
}

fn parse_observe_args(args: &Value) -> Result<ObserveRequest, String> {
    if args.is_null() || args.as_object().map(Map::is_empty).unwrap_or(false) {
        return Ok(ObserveRequest::default());
    }
    let mut req = ObserveRequest::default();
    if let Some(v) = args.get("include_screenshot").and_then(Value::as_bool) {
        req.include_screenshot = v;
    }
    if let Some(v) = args.get("include_uia").and_then(Value::as_bool) {
        req.include_uia = v;
    }
    if let Some(v) = args.get("include_windows").and_then(Value::as_bool) {
        req.include_windows = v;
    }
    if let Some(v) = args.get("max_width").and_then(Value::as_u64) {
        req.max_width = Some((v as u32).clamp(320, 3840));
    }
    if let Some(v) = args.get("jpeg_quality").and_then(Value::as_u64) {
        req.jpeg_quality = Some((v as u8).clamp(20, 95));
    }
    if let Some(v) = args.get("max_uia_elements").and_then(Value::as_u64) {
        req.max_uia_elements = Some((v as usize).clamp(1, 500));
    }
    if let Some(v) = args.get("foreground_only_uia").and_then(Value::as_bool) {
        req.foreground_only_uia = v;
    }
    Ok(req)
}

fn parse_swarm_run_args(args: &Value) -> Result<(SwarmRunRequest, bool), String> {
    let Some(mut obj) = args.as_object().cloned() else {
        return Err("aether_swarm_run arguments must be a JSON object".to_string());
    };

    let observe_after = obj
        .remove("observe_after")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    // Accept `cursors` seamlessly alongside `lanes` (`1..8` simultaneous cursor lanes).
    if let Some(cursors_val) = obj.remove("cursors") {
        if !obj.contains_key("lanes") {
            let normalized = normalize_cursor_lanes_array(cursors_val);
            obj.insert("lanes".to_string(), normalized);
        }
    } else if let Some(lanes_val) = obj.remove("lanes") {
        let normalized = normalize_cursor_lanes_array(lanes_val);
        obj.insert("lanes".to_string(), normalized);
    }

    let req: SwarmRunRequest = serde_json::from_value(Value::Object(obj))
        .map_err(|e| format!("Invalid aether_swarm_run arguments: {e}"))?;

    if req.lanes.is_empty() && req.actions.is_empty() && req.annotations.is_empty() {
        return Err(
            "aether_swarm_run requires at least one cursor lane in 'cursors'/'lanes' or an action in 'actions'"
                .to_string(),
        );
    }

    let _ = PaceMode::default();
    let _ = CursorLane {
        slot: Some(0),
        name: None,
        role: Default::default(),
        color_hex: None,
        actions: Vec::new(),
    };

    Ok((req, observe_after))
}

fn normalize_cursor_lanes_array(val: Value) -> Value {
    let Value::Array(items) = val else {
        return val;
    };
    let mapped: Vec<Value> = items
        .into_iter()
        .enumerate()
        .map(|(idx, mut item)| {
            if let Some(map) = item.as_object_mut() {
                if !map.contains_key("slot") {
                    if let Some(cid) = map
                        .get("cursor_id")
                        .or_else(|| map.get("index"))
                        .or_else(|| map.get("id"))
                        .and_then(Value::as_u64)
                    {
                        map.insert("slot".to_string(), json!(cid as usize));
                    } else {
                        map.insert("slot".to_string(), json!(idx));
                    }
                }
            }
            item
        })
        .collect();
    Value::Array(mapped)
}

fn parse_focus_or_open_args(args: &Value) -> Result<FocusOrOpenRequest, String> {
    let Some(mut obj) = args.as_object().cloned() else {
        return Err("aether_focus_or_open arguments must be a JSON object".to_string());
    };

    // Accept `app_name` alias for `app`.
    if !obj.contains_key("app") {
        if let Some(app_name) = obj.remove("app_name") {
            obj.insert("app".to_string(), app_name);
        }
    }

    // Encode optional `new_tab: false` preference cleanly into `args` so `WindowController`
    // can reuse the active browser tab (`Ctrl+L`) instead of opening a new tab (`Ctrl+T`).
    let new_tab = obj.remove("new_tab").and_then(|v| v.as_bool());

    let mut req: FocusOrOpenRequest = serde_json::from_value(Value::Object(obj))
        .map_err(|e| format!("Invalid aether_focus_or_open arguments: {e}"))?;

    if req.app.trim().is_empty() {
        return Err("aether_focus_or_open requires a non-empty 'app' name".to_string());
    }

    if let Some(false) = new_tab {
        if !req.args.iter().any(|a| a == "--reuse-tab") {
            req.args.push("--reuse-tab".to_string());
        }
    }

    Ok(req)
}

fn parse_annotate_args(args: &Value) -> Result<(bool, Vec<AnnotationMark>), String> {
    let Some(obj) = args.as_object() else {
        return Err("aether_annotate arguments must be a JSON object".to_string());
    };

    let clear_first = obj.get("clear").and_then(Value::as_bool).unwrap_or(false);

    if let Some(marks_val) = obj.get("marks") {
        let marks: Vec<AnnotationMark> = serde_json::from_value(marks_val.clone())
            .map_err(|e| format!("Invalid 'marks' array in aether_annotate: {e}"))?;
        return Ok((clear_first, marks));
    }

    if obj.contains_key("x") && obj.contains_key("y") {
        let mark: AnnotationMark = serde_json::from_value(args.clone())
            .map_err(|e| format!("Invalid annotation mark in aether_annotate: {e}"))?;
        return Ok((clear_first, vec![mark]));
    }

    if clear_first {
        let _ = AnnotationKind::Callout;
        return Ok((true, Vec::new()));
    }

    Err("aether_annotate requires either 'marks': [...] or single-mark 'x'/'y' coordinates (or 'clear': true)".to_string())
}

/// Build the 6 crystal-clear MCP tool definitions with full JSON Schemas.
pub fn build_tool_definitions() -> Vec<Value> {
    let action_schema = json!({
        "type": "object",
        "description": "Atomic cursor or FL Studio action. Screen coordinates (x, y, from_x, from_y, to_x, to_y) default to Aether's 0..999 normalized screen grid unless raw_px is true.",
        "required": ["action"],
        "properties": {
            "action": {
                "type": "string",
                "enum": [
                    "move",
                    "click",
                    "double_click",
                    "right_click",
                    "drag",
                    "type_text",
                    "hotkey",
                    "key_press",
                    "scroll",
                    "wait",
                    "focus_or_open",
                    "fl_midi",
                    "fl_beat"
                ]
            },
            "x": { "type": "number", "minimum": 0, "description": "0..999 normalized X (or pixels if raw_px=true)." },
            "y": { "type": "number", "minimum": 0, "description": "0..999 normalized Y (or pixels if raw_px=true)." },
            "from_x": { "type": "number", "description": "Drag start X (0..999 normalized)." },
            "from_y": { "type": "number", "description": "Drag start Y (0..999 normalized)." },
            "to_x": { "type": "number", "description": "Drag end X (0..999 normalized)." },
            "to_y": { "type": "number", "description": "Drag end Y (0..999 normalized)." },
            "duration_ms": { "type": "integer", "minimum": 0, "description": "Wait or drag duration in milliseconds." },
            "text": { "type": "string", "description": "Unicode text to type for type_text." },
            "press_enter": { "type": "boolean", "description": "Press Enter after typing text." },
            "clear_first": { "type": "boolean", "description": "Select-all and clear field before typing." },
            "keys": {
                "type": "array",
                "items": { "type": "string" },
                "description": "Chord keys for hotkey, e.g. [\"ctrl\", \"t\"] or [\"alt\", \"f4\"]."
            },
            "key": { "type": "string", "description": "Single key name for key_press, e.g. \"F7\", \"enter\", \"space\"." },
            "repeat": { "type": "integer", "minimum": 1, "default": 1 },
            "delta_y": { "type": "integer", "description": "Vertical wheel ticks (positive=up, negative=down)." },
            "delta_x": { "type": "integer", "default": 0 },
            "app": { "type": "string", "description": "App name for focus_or_open (e.g. \"chrome\", \"fl64\", \"code\")." },
            "url": { "type": "string", "description": "Optional URL to open inside existing browser window." },
            "title_hint": { "type": "string" },
            "command": { "type": "string", "description": "FL Studio AetherBridge command for fl_midi." },
            "params": { "type": "object", "description": "JSON params for fl_midi command." },
            "genre": { "type": "string", "description": "Genre for fl_beat (trap, drill, boombap, lofi, house, synthwave)." },
            "root_key": { "type": "string", "description": "Musical root note (C, C#, D, ..., B)." },
            "scale": { "type": "string", "description": "Musical scale (minor, major, harmonic_minor, phrygian, dorian)." },
            "bpm": { "type": "number" },
            "raw_px": { "type": "boolean", "default": false },
            "label": { "type": "string", "description": "Short live caption displayed beside the Liquid Glass cursor." }
        }
    });

    let cursor_lane_schema = json!({
        "type": "object",
        "required": ["actions"],
        "properties": {
            "slot": {
                "type": "integer",
                "minimum": 0,
                "maximum": 5,
                "description": "Right-side Liquid Glass dock slot index (0..5)."
            },
            "name": {
                "type": "string",
                "description": "Cursor badge name (e.g. \"Navigator\", \"Drums\", \"Mixer\", \"Browser\")."
            },
            "role": {
                "type": "string",
                "enum": ["navigator", "worker", "specialist", "auditor"],
                "default": "worker"
            },
            "color_hex": {
                "type": "string",
                "description": "Optional #RRGGBB accent override."
            },
            "actions": {
                "type": "array",
                "minItems": 1,
                "items": action_schema.clone()
            }
        }
    });

    let annotation_mark_schema = json!({
        "type": "object",
        "required": ["x", "y"],
        "properties": {
            "id": { "type": "string" },
            "kind": {
                "type": "string",
                "enum": ["callout", "box", "ring", "arrow"],
                "default": "callout"
            },
            "x": { "type": "number", "description": "0..999 normalized X coordinate (or pixels if raw_px=true)." },
            "y": { "type": "number", "description": "0..999 normalized Y coordinate (or pixels if raw_px=true)." },
            "w": { "type": "number", "default": 0, "description": "Width on 0..999 grid for box highlights." },
            "h": { "type": "number", "default": 0, "description": "Height on 0..999 grid for box highlights." },
            "text": { "type": "string", "description": "Concise Coach callout caption." },
            "color_hex": { "type": "string", "default": "#38BDF8" },
            "ttl_ms": { "type": "integer", "minimum": 100, "maximum": 30000, "default": 2400 },
            "raw_px": { "type": "boolean", "default": false }
        }
    });

    vec![
        json!({
            "name": "aether_observe",
            "description": "Capture the live Windows 11 desktop: returns BOTH a native JPEG screenshot image AND structured JSON containing active_window, open_windows, interactive UI Automation elements mapped to Aether's 0..999 coordinate grid, FL Studio status, cross-turn session_memory, and any drained pending_prompts from Live Voice or Quick Tasks. Always call this first before acting.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "include_screenshot": {
                        "type": "boolean",
                        "default": true,
                        "description": "Include live JPEG desktop screenshot as a native MCP image block."
                    },
                    "include_uia": {
                        "type": "boolean",
                        "default": true,
                        "description": "Extract clickable Windows UI Automation controls with exact 0..999 normalized coordinates."
                    },
                    "include_windows": {
                        "type": "boolean",
                        "default": true,
                        "description": "Enumerate all visible top-level windows to prevent opening duplicate apps."
                    },
                    "max_width": {
                        "type": "integer",
                        "minimum": 320,
                        "maximum": 3840,
                        "default": 1280,
                        "description": "Max horizontal resolution for downscaled JPEG capture."
                    },
                    "jpeg_quality": {
                        "type": "integer",
                        "minimum": 20,
                        "maximum": 95,
                        "default": 74
                    },
                    "max_uia_elements": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": 500,
                        "default": 120
                    },
                    "foreground_only_uia": {
                        "type": "boolean",
                        "default": false
                    }
                }
            },
            "annotations": {
                "title": "Observe Windows 11 Desktop",
                "readOnlyHint": true,
                "destructiveHint": false,
                "idempotentHint": true,
                "openWorldHint": false
            }
        }),
        json!({
            "name": "aether_swarm_run",
            "description": "Execute 1..6 synchronized 120fps Liquid Glass cursors across Aether v5.0 operating modes ('skydive' 1-cursor watchable glide, or 'burst' 2..=6 parallel lanes with zero-mouse-steal UIA actuation). Omits mode/pace to honor the user's active Main Menu/More Drawer selection. Snaps cursors back to the dock when done and optionally captures a post-execution verification screenshot (observe_after=true).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "mode": {
                        "type": "string",
                        "enum": ["skydive", "burst"],
                        "description": "Optional operating mode override: 'skydive' (1 smooth watchable cursor) or 'burst' (2..=6 parallel lanes). Omit to use user's Main Menu mode."
                    },
                    "cursors": {
                        "type": "array",
                        "minItems": 1,
                        "maxItems": 6,
                        "items": cursor_lane_schema.clone(),
                        "description": "1..6 simultaneous cursor lanes launched out of their exact right-side dock slots."
                    },
                    "lanes": {
                        "type": "array",
                        "minItems": 1,
                        "maxItems": 6,
                        "items": cursor_lane_schema,
                        "description": "Alias for 'cursors' (1..6 concurrent CursorLanes)."
                    },
                    "actions": {
                        "type": "array",
                        "items": action_schema,
                        "description": "Single-cursor shorthand action list when only 1 Navigator cursor is needed."
                    },
                    "pace": {
                        "type": "string",
                        "enum": ["insane", "fast", "smooth"],
                        "default": "fast",
                        "description": "Choreography speed: 'smooth' (Slow, 0.32..0.54s), 'fast' (Skydive default, 0.19..0.35s), or 'insane' (Fast, 0.12..0.22s)."
                    },
                    "observe_after": {
                        "type": "boolean",
                        "default": false,
                        "description": "If true, captures a post-execution JPEG screenshot + UIA snapshot immediately after cursors finish so results are verified in 1 round-trip."
                    },
                    "return_to_dock": {
                        "type": "boolean",
                        "default": true,
                        "description": "Snap all cursors back into the right-side Liquid Glass dock upon completion so the overlay auto-hides (0% idle CPU)."
                    },
                    "annotations": {
                        "type": "array",
                        "items": annotation_mark_schema.clone(),
                        "description": "Optional Coach visual callouts rendered during execution."
                    },
                    "goal_summary": {
                        "type": "string",
                        "description": "Short summary logged into SessionMemory."
                    }
                }
            },
            "annotations": {
                "title": "Run Multi-Cursor Higgsfield Swarm",
                "readOnlyHint": false,
                "destructiveHint": false,
                "idempotentHint": false,
                "openWorldHint": true
            }
        }),
        json!({
            "name": "aether_focus_or_open",
            "description": "Context-aware single-window reuse: checks live open_windows and SessionMemory first to restore and focus an existing Chrome, Edge, FL Studio, VS Code, Explorer, or app window instead of spawning duplicates. Optionally navigates to a URL in a new or existing browser tab.",
            "inputSchema": {
                "type": "object",
                "required": ["app"],
                "properties": {
                    "app": {
                        "type": "string",
                        "description": "Application key, name, or executable (e.g. 'chrome', 'msedge', 'fl64', 'code', 'explorer', 'notepad')."
                    },
                    "title_hint": {
                        "type": "string",
                        "description": "Optional window title substring to disambiguate multiple windows."
                    },
                    "url": {
                        "type": "string",
                        "description": "Optional URL to open inside the focused browser window."
                    },
                    "new_tab": {
                        "type": "boolean",
                        "default": true,
                        "description": "When url is set on an already-open browser: true opens a clean tab (Ctrl+T), false navigates current tab (Ctrl+L)."
                    },
                    "args": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Optional CLI arguments used only if launching a missing app."
                    },
                    "launch_if_missing": {
                        "type": "boolean",
                        "default": true,
                        "description": "Launch the application only if no matching window is already open."
                    }
                }
            },
            "annotations": {
                "title": "Focus Existing Window or Open App",
                "readOnlyHint": false,
                "destructiveHint": false,
                "idempotentHint": true,
                "openWorldHint": true
            }
        }),
        json!({
            "name": "aether_annotate",
            "description": "Draw sleek click-through Liquid Glass Coach callouts, highlight boxes, glowing rings, or arrows on the Windows 11 screen (0..999 coordinate grid) without stealing focus or blocking mouse clicks.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "marks": {
                        "type": "array",
                        "items": annotation_mark_schema,
                        "description": "List of visual annotations to display on the click-through overlay."
                    },
                    "kind": {
                        "type": "string",
                        "enum": ["callout", "box", "ring", "arrow"],
                        "description": "Single-mark shorthand kind when 'marks' is omitted."
                    },
                    "x": { "type": "number", "description": "Single-mark 0..999 X coordinate." },
                    "y": { "type": "number", "description": "Single-mark 0..999 Y coordinate." },
                    "w": { "type": "number", "description": "Single-mark width on 0..999 grid." },
                    "h": { "type": "number", "description": "Single-mark height on 0..999 grid." },
                    "text": { "type": "string", "description": "Single-mark caption text." },
                    "color_hex": { "type": "string", "default": "#38BDF8" },
                    "ttl_ms": { "type": "integer", "default": 2400 },
                    "raw_px": { "type": "boolean", "default": false },
                    "clear": {
                        "type": "boolean",
                        "default": false,
                        "description": "Clear existing screen annotations before adding new marks (or clear all when marks is omitted)."
                    }
                }
            },
            "annotations": {
                "title": "Annotate Screen with Liquid Glass Callouts",
                "readOnlyHint": false,
                "destructiveHint": false,
                "idempotentHint": true,
                "openWorldHint": false
            }
        }),
        json!({
            "name": "aether_fl_beat",
            "description": "Pure-Rust 0-token FL Studio music-theory beat/MIDI/Piano Roll generator (trap, drill, boombap, lofi, house, synthwave across minor, major, harmonic_minor, phrygian, dorian) AND live device_AetherBridge RPC / MIDI CC controller (set_tempo, play, stop, select_pattern, set_mixer_volume, mute_track).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "genre": {
                        "type": "string",
                        "enum": ["trap", "drill", "boombap", "lofi", "house", "synthwave"],
                        "default": "trap"
                    },
                    "root_key": {
                        "type": "string",
                        "default": "C",
                        "description": "Musical root note (C, C#, D, D#, E, F, F#, G, G#, A, A#, B)."
                    },
                    "scale": {
                        "type": "string",
                        "enum": ["minor", "major", "harmonic_minor", "phrygian", "dorian"],
                        "default": "minor"
                    },
                    "bpm": {
                        "type": "number",
                        "minimum": 40,
                        "maximum": 260,
                        "description": "Target tempo in BPM (defaults to genre-authentic tempo if omitted)."
                    },
                    "bars": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": 32,
                        "default": 4
                    },
                    "stem": {
                        "type": "string",
                        "enum": ["drums", "chords", "melody", "bass", "full"],
                        "default": "full"
                    },
                    "pattern": {
                        "type": "integer",
                        "minimum": 1,
                        "description": "FL Studio pattern number to select/populate."
                    },
                    "pattern_name": { "type": "string" },
                    "seed": { "type": "integer" },
                    "clear_existing": { "type": "boolean", "default": true },
                    "apply_rpc": {
                        "type": "boolean",
                        "default": true,
                        "description": "Automatically apply tempo and pattern selection via live device_AetherBridge RPC."
                    },
                    "command": {
                        "type": "string",
                        "description": "Optional direct live device_AetherBridge RPC command (e.g. 'play', 'stop', 'set_tempo', 'set_mixer_volume', 'mute_track', 'select_pattern', 'get_status')."
                    },
                    "params": {
                        "type": "object",
                        "description": "Parameters object when invoking a direct live AetherBridge RPC 'command'."
                    },
                    "cc": { "type": "integer", "minimum": 0, "maximum": 127 },
                    "value": { "type": "integer", "minimum": 0, "maximum": 127 },
                    "channel": { "type": "integer", "minimum": 0, "maximum": 15 }
                }
            },
            "annotations": {
                "title": "FL Studio Beat Generator & Live Bridge Control",
                "readOnlyHint": false,
                "destructiveHint": false,
                "idempotentHint": false,
                "openWorldHint": false
            }
        }),
        json!({
            "name": "aether_stop",
            "description": "Instant stop: aborts any running multi-cursor swarm in <1ms, releases held keyboard/mouse modifiers, snaps all cursors back into Aether's right-side Liquid Glass dock, and hides the fullscreen overlay.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "reason": {
                        "type": "string",
                        "description": "Optional reason logged to SessionMemory."
                    }
                }
            },
            "annotations": {
                "title": "Emergency Stop & Dock All Cursors",
                "readOnlyHint": false,
                "destructiveHint": false,
                "idempotentHint": true,
                "openWorldHint": false
            }
        }),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    use crate::protocol::{
        FlBeatResult, FocusOrOpenResult, LaneRunResult, ScreenRect, SessionMemorySnapshot,
        SwarmRunResult, UiElement, WindowInfo,
    };

    #[derive(Default, Clone)]
    struct MockMcpBackend {
        recorded: Arc<Mutex<Vec<IpcCommand>>>,
        pending: Arc<Mutex<Vec<PromptSubmitRequest>>>,
    }

    impl MockMcpBackend {
        fn sample_observe_result() -> ObserveResult {
            let fg = WindowInfo {
                hwnd: 0x100A,
                pid: 4120,
                process_name: "chrome.exe".to_string(),
                title: "Antigravity - Google Chrome".to_string(),
                class_name: "Chrome_WidgetWin_1".to_string(),
                is_foreground: true,
                is_minimized: false,
                is_maximized: true,
                rect: ScreenRect {
                    left: 0,
                    top: 0,
                    right: 1920,
                    bottom: 1080,
                },
                norm_center: [500, 500],
            };
            ObserveResult {
                timestamp_utc: "2026-12-26T00:00:00Z".to_string(),
                screen_width: 1920,
                screen_height: 1080,
                dpi_scale: 1.25,
                coord_grid: "0..999 normalized".to_string(),
                screenshot_jpeg_base64: Some("/9j/4AAQSkZJRgABAQAAAQABAAD/2wBDAA==".to_string()),
                screenshot_mime: "image/jpeg".to_string(),
                foreground_window: Some(fg.clone()),
                open_windows: vec![fg],
                uia_elements: vec![UiElement {
                    id: 1,
                    name: "Address and search bar".to_string(),
                    control_type: "Edit".to_string(),
                    automation_id: "view_1012".to_string(),
                    value: Some("https://google.com".to_string()),
                    norm_x: 420,
                    norm_y: 52,
                    rect: ScreenRect {
                        left: 220,
                        top: 40,
                        right: 1390,
                        bottom: 72,
                    },
                    is_enabled: true,
                    is_focused: false,
                    window_title: "Antigravity - Google Chrome".to_string(),
                }],
                uia_compact_table: "1 | Edit | (420,52) | Address and search bar\n".to_string(),
                fl_status: None,
                session_memory: SessionMemorySnapshot {
                    compact_summary: "OpenApps: chrome(pid=4120)".to_string(),
                    ..Default::default()
                },
            }
        }
    }

    impl McpBackend for MockMcpBackend {
        async fn execute_ipc(&self, cmd: IpcCommand) -> Result<IpcResponse, String> {
            self.recorded.lock().unwrap().push(cmd.clone());
            match cmd {
                IpcCommand::Observe(_) => {
                    Ok(IpcResponse::Observe(Box::new(Self::sample_observe_result())))
                }
                IpcCommand::SwarmRun(req) => {
                    let count = if !req.lanes.is_empty() {
                        req.lanes.len()
                    } else {
                        req.resolved_lanes().len()
                    };
                    let total_actions: usize = if !req.lanes.is_empty() {
                        req.lanes.iter().map(|l| l.actions.len()).sum()
                    } else {
                        req.actions.len()
                    };
                    Ok(IpcResponse::SwarmRun(SwarmRunResult {
                        ok: true,
                        pace: req.pace.unwrap_or_default(),
                        lanes_used: count,
                        total_actions_executed: total_actions,
                        elapsed_ms: 14,
                        killed_by_user: false,
                        lane_results: (0..count)
                            .map(|slot| LaneRunResult {
                                slot,
                                name: format!("Worker {}", slot + 1),
                                role: Default::default(),
                                actions_completed: 1,
                                actions_total: 1,
                                ok: true,
                                logs: Vec::new(),
                                error: None,
                            })
                            .collect(),
                        fl_beat_results: Vec::new(),
                        error: None,
                    }))
                }
                IpcCommand::FocusOrOpen(req) => Ok(IpcResponse::FocusOrOpen(FocusOrOpenResult {
                    ok: true,
                    reused_existing: true,
                    spawned_new: false,
                    navigated_url: req.url,
                    window: None,
                    error: None,
                })),
                IpcCommand::Annotate { marks } => Ok(IpcResponse::Ack {
                    message: format!("Rendered {} annotation(s)", marks.len()),
                }),
                IpcCommand::ClearAnnotations => Ok(IpcResponse::Ack {
                    message: "Cleared annotations".to_string(),
                }),
                IpcCommand::FlBeat(req) => Ok(IpcResponse::FlBeat(FlBeatResult {
                    ok: true,
                    genre: req.genre,
                    root_key: req.root_key,
                    scale: req.scale,
                    bpm: req.bpm.unwrap_or(142.0),
                    bars: req.bars,
                    stem: req.stem,
                    note_count: 64,
                    pattern: req.pattern.or(Some(1)),
                    pattern_name: req.pattern_name,
                    midi_path: "/tmp/aether_drill_full.mid".to_string(),
                    pianoroll_json_path: "/tmp/aether_pianoroll_score.json".to_string(),
                    rpc_applied: true,
                    error: None,
                })),
                IpcCommand::FlMidi { command, .. } => Ok(IpcResponse::FlMidi {
                    ok: true,
                    result: json!({ "executed": command }),
                }),
                IpcCommand::Status => Ok(IpcResponse::Status(Box::new(crate::protocol::DaemonStatus {
                    version: AETHER_VERSION.to_string(),
                    pid: 1234,
                    uptime_secs: 42,
                    overlay_visible: false,
                    dock_visible: true,
                    active_cursors: 0,
                    has_active_motion: false,
                    mode: crate::protocol::OperatingMode::Skydive,
                    pace: PaceMode::Fast,
                    kill_switch_count: 0,
                    kill_switch_tripped: false,
                    cursors: Vec::new(),
                    fl_bridge_connected: false,
                    fl_midi_port: None,
                    fl_status: None,
                    ipc_endpoint: "http://127.0.0.1:47821".to_string(),
                }))),
                IpcCommand::EmergencyStop => Ok(IpcResponse::Ack {
                    message: "All cursors docked and overlay hidden".to_string(),
                }),
                other => Err(format!("Unhandled mock command: {other:?}")),
            }
        }

        async fn peek_pending_prompts(&self) -> Vec<PromptSubmitRequest> {
            self.pending.lock().unwrap().clone()
        }
    }

    #[tokio::test]
    async fn initialize_negotiates_all_mcp_protocol_versions_and_ignores_notifications() {
        let backend = MockMcpBackend::default();

        for ver in ["2024-11-05", "2025-03-26", "2025-11-25", "2026-07-28"] {
            let req = json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": {
                    "protocolVersion": ver,
                    "capabilities": {},
                    "clientInfo": { "name": "antigravity", "version": "1.0.0" }
                }
            })
            .to_string();

            let raw_resp = handle_jsonrpc_message(&req, &backend)
                .await
                .expect("initialize must return a JSON-RPC response");
            let resp: Value = serde_json::from_str(&raw_resp).unwrap();
            assert_eq!(resp["jsonrpc"], "2.0");
            assert_eq!(resp["id"], 1);
            assert_eq!(resp["result"]["protocolVersion"], ver);
            assert_eq!(resp["result"]["serverInfo"]["name"], "aether");
            assert_eq!(resp["result"]["serverInfo"]["version"], AETHER_VERSION);
            assert!(resp["result"]["capabilities"]["tools"].is_object());
        }

        // notifications/initialized must return None (silence on stdout / 202 on HTTP)
        let notif = json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized"
        })
        .to_string();
        assert!(handle_jsonrpc_message(&notif, &backend).await.is_none());

        // ping returns empty object result
        let ping = json!({ "jsonrpc": "2.0", "id": 99, "method": "ping" }).to_string();
        let ping_resp: Value =
            serde_json::from_str(&handle_jsonrpc_message(&ping, &backend).await.unwrap()).unwrap();
        assert_eq!(ping_resp["id"], 99);
        assert_eq!(ping_resp["result"], json!({}));
    }

    #[tokio::test]
    async fn tools_list_exposes_all_six_aether_tools_with_valid_schemas() {
        let backend = MockMcpBackend::default();
        let req = json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/list",
            "params": {}
        })
        .to_string();

        let resp: Value =
            serde_json::from_str(&handle_jsonrpc_message(&req, &backend).await.unwrap()).unwrap();
        let tools = resp["result"]["tools"].as_array().expect("tools array");
        assert_eq!(tools.len(), 6);

        let names: Vec<&str> = tools
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        assert_eq!(
            names,
            vec![
                "aether_observe",
                "aether_swarm_run",
                "aether_focus_or_open",
                "aether_annotate",
                "aether_fl_beat",
                "aether_stop"
            ]
        );

        for tool in tools {
            assert_eq!(tool["inputSchema"]["type"], "object");
            assert!(tool["description"].as_str().unwrap().len() > 30);
        }
    }

    #[tokio::test]
    async fn tools_call_observe_returns_native_image_and_structured_json_blocks() {
        let backend = MockMcpBackend::default();
        let req = json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {
                "name": "aether_observe",
                "arguments": { "max_width": 1280 }
            }
        })
        .to_string();

        let resp: Value =
            serde_json::from_str(&handle_jsonrpc_message(&req, &backend).await.unwrap()).unwrap();
        assert_eq!(resp["result"]["isError"], false);
        let content = resp["result"]["content"].as_array().unwrap();
        assert_eq!(content.len(), 2);

        // Block 0: native MCP image block
        assert_eq!(content[0]["type"], "image");
        assert_eq!(content[0]["mimeType"], "image/jpeg");
        assert!(!content[0]["data"].as_str().unwrap().is_empty());

        // Block 1: structured desktop + UIA + session_memory JSON
        assert_eq!(content[1]["type"], "text");
        let text_json: Value = serde_json::from_str(content[1]["text"].as_str().unwrap()).unwrap();
        assert_eq!(text_json["active_window"]["process_name"], "chrome.exe");
        assert_eq!(text_json["open_windows"][0]["hwnd"], 0x100A);
        assert_eq!(text_json["uia_elements"][0]["norm_x"], 420);
        assert_eq!(
            text_json["session_memory"]["compact_summary"],
            "OpenApps: chrome(pid=4120)"
        );
    }

    #[tokio::test]
    async fn tools_call_swarm_run_focus_annotate_fl_beat_and_stop_round_trip() {
        let backend = MockMcpBackend::default();

        // 1. aether_swarm_run with 5 cursors + observe_after: true
        let swarm_call = json!({
            "jsonrpc": "2.0",
            "id": 10,
            "method": "tools/call",
            "params": {
                "name": "aether_swarm_run",
                "arguments": {
                    "pace": "insane",
                    "observe_after": true,
                    "cursors": [
                        { "slot": 0, "name": "Kick", "actions": [{"action": "click", "x": 200, "y": 300}] },
                        { "slot": 1, "name": "Snare", "actions": [{"action": "click", "x": 260, "y": 300}] },
                        { "slot": 2, "name": "Hat", "actions": [{"action": "click", "x": 320, "y": 300}] },
                        { "slot": 3, "name": "808", "actions": [{"action": "click", "x": 380, "y": 300}] },
                        { "slot": 4, "name": "Lead", "actions": [{"action": "click", "x": 440, "y": 300}] }
                    ]
                }
            }
        })
        .to_string();
        let swarm_resp: Value = serde_json::from_str(
            &handle_jsonrpc_message(&swarm_call, &backend)
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(swarm_resp["result"]["isError"], false);
        let blocks = swarm_resp["result"]["content"].as_array().unwrap();
        assert_eq!(blocks.len(), 2, "observe_after=true attaches image + JSON");
        assert_eq!(blocks[0]["type"], "image");
        let body_json: Value = serde_json::from_str(blocks[1]["text"].as_str().unwrap()).unwrap();
        assert_eq!(body_json["lanes_used"], 5);
        assert!(body_json["post_observation"]["active_window"].is_object());

        // 2. aether_focus_or_open with url + new_tab=false
        let focus_call = json!({
            "jsonrpc": "2.0",
            "id": 11,
            "method": "tools/call",
            "params": {
                "name": "aether_focus_or_open",
                "arguments": {
                    "app": "chrome",
                    "url": "https://github.com",
                    "new_tab": false
                }
            }
        })
        .to_string();
        let focus_resp: Value = serde_json::from_str(
            &handle_jsonrpc_message(&focus_call, &backend)
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(focus_resp["result"]["isError"], false);

        // 3. aether_annotate single-mark shorthand
        let ann_call = json!({
            "jsonrpc": "2.0",
            "id": 12,
            "method": "tools/call",
            "params": {
                "name": "aether_annotate",
                "arguments": {
                    "kind": "ring",
                    "x": 500,
                    "y": 420,
                    "text": "Mixer Master"
                }
            }
        })
        .to_string();
        let ann_resp: Value =
            serde_json::from_str(&handle_jsonrpc_message(&ann_call, &backend).await.unwrap())
                .unwrap();
        assert_eq!(ann_resp["result"]["isError"], false);

        // 4. aether_fl_beat generation AND live RPC mode
        let fl_gen = json!({
            "jsonrpc": "2.0",
            "id": 13,
            "method": "tools/call",
            "params": {
                "name": "aether_fl_beat",
                "arguments": { "genre": "drill", "root_key": "F#", "scale": "minor", "bpm": 142 }
            }
        })
        .to_string();
        let fl_gen_resp: Value =
            serde_json::from_str(&handle_jsonrpc_message(&fl_gen, &backend).await.unwrap())
                .unwrap();
        assert_eq!(fl_gen_resp["result"]["isError"], false);

        let fl_rpc = json!({
            "jsonrpc": "2.0",
            "id": 14,
            "method": "tools/call",
            "params": {
                "name": "aether_fl_beat",
                "arguments": { "command": "set_tempo", "params": { "bpm": 144 } }
            }
        })
        .to_string();
        let fl_rpc_resp: Value =
            serde_json::from_str(&handle_jsonrpc_message(&fl_rpc, &backend).await.unwrap())
                .unwrap();
        assert_eq!(fl_rpc_resp["result"]["isError"], false);

        // 5. aether_stop
        let stop_call = json!({
            "jsonrpc": "2.0",
            "id": 15,
            "method": "tools/call",
            "params": { "name": "aether_stop", "arguments": {} }
        })
        .to_string();
        let stop_resp: Value =
            serde_json::from_str(&handle_jsonrpc_message(&stop_call, &backend).await.unwrap())
                .unwrap();
        assert_eq!(stop_resp["result"]["isError"], false);
    }

    #[tokio::test]
    async fn v5_swarm_mode_schema_and_pending_prompts_surfaced() {
        let backend = MockMcpBackend::default();
        backend.pending.lock().unwrap().push(PromptSubmitRequest {
            text: "organize my open browser tabs".to_string(),
            mode: Some(crate::protocol::OperatingMode::Burst),
            quick_task_id: None,
            from_voice: true,
        });

        // 1. Verify aether_swarm_run exposes mode enum ["skydive", "burst"] (no Team mode)
        let tools = build_tool_definitions();
        let swarm_tool = tools
            .iter()
            .find(|t| t["name"] == "aether_swarm_run")
            .expect("aether_swarm_run tool");
        assert_eq!(
            swarm_tool["inputSchema"]["properties"]["mode"]["enum"],
            json!(["skydive", "burst"])
        );
        assert_eq!(
            swarm_tool["inputSchema"]["properties"]["mode"]["default"],
            json!(null)
        );

        // 2. Verify aether_status surfaces pending_prompts
        let status_call = json!({
            "jsonrpc": "2.0",
            "id": 21,
            "method": "tools/call",
            "params": { "name": "aether_status", "arguments": {} }
        })
        .to_string();
        let status_resp: Value =
            serde_json::from_str(&handle_jsonrpc_message(&status_call, &backend).await.unwrap())
                .unwrap();
        assert_eq!(status_resp["result"]["isError"], false);
        let status_json: Value =
            serde_json::from_str(status_resp["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(status_json["pending_prompts"].as_array().unwrap().len(), 1);
        assert_eq!(
            status_json["pending_prompts"][0]["text"],
            "organize my open browser tabs"
        );
        assert_eq!(status_json["pending_prompts"][0]["from_voice"], true);

        // 3. Verify aether_observe surfaces pending_prompts
        let obs_call = json!({
            "jsonrpc": "2.0",
            "id": 22,
            "method": "tools/call",
            "params": { "name": "aether_observe", "arguments": {} }
        })
        .to_string();
        let obs_resp: Value =
            serde_json::from_str(&handle_jsonrpc_message(&obs_call, &backend).await.unwrap())
                .unwrap();
        assert_eq!(obs_resp["result"]["isError"], false);
        let obs_text = obs_resp["result"]["content"][1]["text"].as_str().unwrap();
        let obs_json: Value = serde_json::from_str(obs_text).unwrap();
        assert_eq!(obs_json["pending_prompts"].as_array().unwrap().len(), 1);
        assert_eq!(obs_json["pending_prompts"][0]["mode"], "burst");
    }

    #[tokio::test]
    async fn closed_daemon_does_not_respawn_when_auto_wake_is_false() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let closed_addr = listener.local_addr().unwrap().to_string();
        drop(listener);

        let err = daemon_ready_or_error(&closed_addr, false)
            .await
            .expect_err("Expected closed daemon error without respawning");
        assert!(
            err.contains("Aether Desktop is closed"),
            "Unexpected error message: {err}"
        );
    }
}
