//! OpenAI Realtime API (`wss://api.openai.com/v1/realtime`) WebSocket client for Aether v6.0.
//!
//! Optional secondary provider alongside Gemini Live (default Free Tier). Streams live PCM16
//! microphone audio (`input_audio_buffer.append`), desktop JPEG frames, and Skydive tool calls.

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine as _;
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::Message;

use crate::live::protocol::{
    parse_action_call, skydive_system_instruction, skydive_tool_specs, LiveInbound, LiveOutbound,
};

/// Build the initial OpenAI Realtime `session.update` payload with Skydive tool declarations.
pub fn build_openai_session_update(screen_w: u32, screen_h: u32) -> Value {
    let tools: Vec<Value> = skydive_tool_specs()
        .into_iter()
        .map(|spec| {
            json!({
                "type": "function",
                "name": spec["name"],
                "description": spec["description"],
                "parameters": spec["parameters"]
            })
        })
        .collect();

    json!({
        "type": "session.update",
        "session": {
            "modalities": ["audio", "text"],
            "instructions": skydive_system_instruction(screen_w, screen_h),
            "input_audio_format": "pcm16",
            "output_audio_format": "pcm16",
            "input_audio_transcription": { "model": "whisper-1" },
            "turn_detection": { "type": "server_vad" },
            "tools": tools,
            "tool_choice": "auto"
        }
    })
}

/// Encode a [`LiveOutbound`] event into one or more OpenAI Realtime JSON payloads.
pub fn encode_openai_outbound(msg: &LiveOutbound) -> Vec<Value> {
    match msg {
        LiveOutbound::AudioPcm16k(pcm) => vec![json!({
            "type": "input_audio_buffer.append",
            "audio": B64.encode(pcm)
        })],
        LiveOutbound::VideoFrameJpeg(jpeg) => {
            let data_url = format!("data:image/jpeg;base64,{}", B64.encode(jpeg));
            vec![json!({
                "type": "conversation.item.create",
                "item": {
                    "type": "message",
                    "role": "user",
                    "content": [
                        {
                            "type": "input_image",
                            "image_url": data_url
                        }
                    ]
                }
            })]
        }
        LiveOutbound::TextInput(text) => vec![
            json!({
                "type": "conversation.item.create",
                "item": {
                    "type": "message",
                    "role": "user",
                    "content": [{ "type": "input_text", "text": text }]
                }
            }),
            json!({ "type": "response.create" }),
        ],
        LiveOutbound::ToolResult {
            call_id,
            ok,
            message,
            ..
        } => vec![
            json!({
                "type": "conversation.item.create",
                "item": {
                    "type": "function_call_output",
                    "call_id": call_id,
                    "output": json!({ "ok": ok, "result": message }).to_string()
                }
            }),
            json!({ "type": "response.create" }),
        ],
        LiveOutbound::Shutdown => Vec::new(),
    }
}

/// Decode an OpenAI Realtime server event into zero or more [`LiveInbound`] events.
pub fn decode_openai_inbound(val: &Value) -> Vec<LiveInbound> {
    let mut events = Vec::new();
    let kind = val.get("type").and_then(Value::as_str).unwrap_or("");

    match kind {
        "session.created" | "session.updated" => {
            events.push(LiveInbound::Ready);
        }
        "input_audio_buffer.speech_started" => {
            events.push(LiveInbound::Interrupted);
        }
        "conversation.item.input_audio_transcription.completed" => {
            if let Some(t) = val.get("transcript").and_then(Value::as_str) {
                if !t.trim().is_empty() {
                    events.push(LiveInbound::UserTranscript {
                        text: t.to_string(),
                        is_final: true,
                    });
                }
            }
        }
        "response.audio_transcript.delta" => {
            if let Some(delta) = val.get("delta").and_then(Value::as_str) {
                if !delta.is_empty() {
                    events.push(LiveInbound::ModelTranscript {
                        text: delta.to_string(),
                        is_final: false,
                    });
                }
            }
        }
        "response.audio.delta" => {
            if let Some(b64) = val.get("delta").and_then(Value::as_str) {
                if let Ok(pcm) = B64.decode(b64) {
                    events.push(LiveInbound::AudioPcm24k(pcm));
                }
            }
        }
        "response.function_call_arguments.done" => {
            let call_id = val
                .get("call_id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let name = val
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let args_raw = val
                .get("arguments")
                .and_then(Value::as_str)
                .unwrap_or("{}");
            let args: Value = serde_json::from_str(args_raw).unwrap_or(Value::Null);
            match parse_action_call(&name, &args) {
                Ok(action) => events.push(LiveInbound::ActionCall {
                    call_id,
                    name,
                    action,
                }),
                Err(err) => events.push(LiveInbound::Error(format!(
                    "Failed parsing OpenAI tool call '{name}': {err}"
                ))),
            }
        }
        "response.done" => {
            events.push(LiveInbound::TurnComplete);
        }
        "error" => {
            let msg = val
                .get("error")
                .and_then(|e| e.get("message"))
                .and_then(Value::as_str)
                .unwrap_or("Unknown OpenAI Realtime error");
            events.push(LiveInbound::Error(msg.to_string()));
        }
        _ => {}
    }

    events
}

/// Run a live bidirectional OpenAI Realtime WebSocket session until shutdown or error.
pub async fn run_openai_realtime_transport(
    api_key: String,
    model: String,
    screen_w: u32,
    screen_h: u32,
    mut outbound_rx: mpsc::Receiver<LiveOutbound>,
    inbound_tx: mpsc::Sender<LiveInbound>,
) -> Result<(), String> {
    let url = format!("wss://api.openai.com/v1/realtime?model={model}");
    let mut req = url
        .into_client_request()
        .map_err(|e| format!("Invalid OpenAI Realtime URL: {e}"))?;
    let auth_val = HeaderValue::from_str(&format!("Bearer {api_key}"))
        .map_err(|e| format!("Invalid OpenAI API key header: {e}"))?;
    req.headers_mut().insert("Authorization", auth_val);
    req.headers_mut()
        .insert("OpenAI-Beta", HeaderValue::from_static("realtime=v1"));

    let (ws_stream, _resp) = tokio_tungstenite::connect_async(req)
        .await
        .map_err(|e| format!("OpenAI Realtime WebSocket connect failed: {e}"))?;
    let (mut ws_write, mut ws_read) = ws_stream.split();

    let session_update = build_openai_session_update(screen_w, screen_h);
    ws_write
        .send(Message::Text(session_update.to_string()))
        .await
        .map_err(|e| format!("OpenAI Realtime session.update failed: {e}"))?;

    let mut reader_task = tokio::spawn(async move {
        while let Some(frame) = ws_read.next().await {
            match frame {
                Ok(Message::Text(txt)) => {
                    if let Ok(val) = serde_json::from_str::<Value>(&txt) {
                        for ev in decode_openai_inbound(&val) {
                            if inbound_tx.send(ev).await.is_err() {
                                return Ok(());
                            }
                        }
                    }
                }
                Ok(Message::Close(_)) => return Ok(()),
                Ok(_) => {}
                Err(e) => {
                    let _ = inbound_tx
                        .send(LiveInbound::Error(format!(
                            "OpenAI Realtime read error: {e}"
                        )))
                        .await;
                    return Err(format!("OpenAI Realtime read error: {e}"));
                }
            }
        }
        Ok(())
    });

    let mut writer_err: Option<String> = None;
    loop {
        tokio::select! {
            maybe_out = outbound_rx.recv() => {
                match maybe_out {
                    Some(LiveOutbound::Shutdown) | None => {
                        let _ = ws_write.send(Message::Close(None)).await;
                        break;
                    }
                    Some(msg) => {
                        for payload in encode_openai_outbound(&msg) {
                            if let Err(e) = ws_write.send(Message::Text(payload.to_string())).await {
                                writer_err = Some(format!("OpenAI Realtime send failed: {e}"));
                                break;
                            }
                        }
                        if writer_err.is_some() {
                            break;
                        }
                    }
                }
            }
            res = &mut reader_task => {
                if let Ok(Err(e)) = res {
                    writer_err = Some(e);
                }
                break;
            }
        }
    }

    reader_task.abort();
    match writer_err {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::live::protocol::SkydiveAction;

    #[test]
    fn builds_openai_session_update_and_decodes_function_call() {
        let upd = build_openai_session_update(1920, 1080);
        assert_eq!(upd["type"], "session.update");
        assert_eq!(upd["session"]["tools"].as_array().unwrap().len(), 8);

        let evs = decode_openai_inbound(&json!({
            "type": "response.function_call_arguments.done",
            "call_id": "oa-1",
            "name": "type_text",
            "arguments": "{\"text\":\"hello world\",\"press_enter\":true}"
        }));
        assert_eq!(evs.len(), 1);
        assert!(matches!(
            &evs[0],
            LiveInbound::ActionCall {
                action: SkydiveAction::TypeText { text, press_enter: true },
                ..
            } if text == "hello world"
        ));
    }
}
