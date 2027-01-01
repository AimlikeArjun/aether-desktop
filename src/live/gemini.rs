//! Google Gemini Live API (`v1beta` `BidiGenerateContent` WebSocket) client for Aether v6.0.
//!
//! Connects directly to `models/gemini-live-1` (available **free of charge** on Google AI Studio
//! Free Tier!) over a single persistent TLS WebSocket (`tokio-tungstenite` + `rustls`), streaming:
//! - Live desktop video frames (`realtimeInput.video` — `image/jpeg`)
//! - Live 16 kHz PCM16 microphone audio (`realtimeInput.audio` — `audio/pcm;rate=16000`)
//! - Mid-task text redirection (`realtimeInput.text`)
//! - Low-latency tool calls (`toolCall.functionCalls` -> `toolResponse.functionResponses`)
//! - Live 24 kHz PCM16 voice responses + barge-in interruption (`serverContent.interrupted`)

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine as _;
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;

use crate::live::protocol::{
    parse_action_call, skydive_system_instruction, skydive_tool_specs, LiveInbound, LiveOutbound,
};

/// Canonical Gemini Live `v1beta` `BidiGenerateContent` WebSocket base URL.
pub const GEMINI_LIVE_WS_BASE: &str =
    "wss://generativelanguage.googleapis.com/ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContent";

/// Build the initial `BidiGenerateContentSetup` JSON payload for `gemini-live-1`.
///
/// Follows the `v1beta` `BidiGenerateContent` contract strictly:
/// - `model` prefixed with `models/`
/// - `thinkingLevel` in **UPPERCASE** (`"MINIMAL"`)
/// - `contextWindowCompression: { slidingWindow: {} }` so continuous video+audio sessions don't stop at 2 minutes
/// - `inputAudioTranscription` & `outputAudioTranscription` enabled for live captions
pub fn build_gemini_setup_message(model: &str, screen_w: u32, screen_h: u32) -> Value {
    let model_resource = if model.starts_with("models/") {
        model.to_string()
    } else {
        format!("models/{model}")
    };

    json!({
        "setup": {
            "model": model_resource,
            "generationConfig": {
                "responseModalities": ["AUDIO"],
                "thinkingConfig": {
                    "thinkingLevel": "MINIMAL"
                },
                "speechConfig": {
                    "voiceConfig": {
                        "prebuiltVoiceConfig": {
                            "voiceName": "Fola"
                        }
                    }
                }
            },
            "systemInstruction": {
                "parts": [
                    { "text": skydive_system_instruction(screen_w, screen_h) }
                ]
            },
            "tools": [
                {
                    "functionDeclarations": skydive_tool_specs()
                }
            ],
            "contextWindowCompression": {
                "slidingWindow": {}
            },
            "inputAudioTranscription": {},
            "outputAudioTranscription": {}
        }
    })
}

/// Encode a [`LiveOutbound`] message into a `BidiGenerateContentClientMessage` JSON payload.
pub fn encode_gemini_outbound(msg: &LiveOutbound) -> Option<Value> {
    match msg {
        LiveOutbound::VideoFrameJpeg(jpeg) => Some(json!({
            "realtimeInput": {
                "video": {
                    "mimeType": "image/jpeg",
                    "data": B64.encode(jpeg)
                }
            }
        })),
        LiveOutbound::AudioPcm16k(pcm) => Some(json!({
            "realtimeInput": {
                "audio": {
                    "mimeType": "audio/pcm;rate=16000",
                    "data": B64.encode(pcm)
                }
            }
        })),
        LiveOutbound::TextInput(text) => Some(json!({
            "realtimeInput": {
                "text": text
            }
        })),
        LiveOutbound::ToolResult {
            call_id,
            name,
            ok,
            message,
        } => Some(json!({
            "toolResponse": {
                "functionResponses": [
                    {
                        "id": call_id,
                        "name": name,
                        "response": {
                            "ok": ok,
                            "result": message
                        }
                    }
                ]
            }
        })),
        LiveOutbound::Shutdown => None,
    }
}

/// Decode a `BidiGenerateContentServerMessage` JSON payload into zero or more [`LiveInbound`] events.
pub fn decode_gemini_inbound(val: &Value) -> Vec<LiveInbound> {
    let mut events = Vec::new();

    if val.get("setupComplete").is_some() {
        events.push(LiveInbound::Ready);
    }

    if val.get("goAway").is_some() {
        events.push(LiveInbound::GoAway);
    }

    if let Some(cancel) = val.get("toolCallCancellation") {
        let ids: Vec<String> = cancel
            .get("ids")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(ToOwned::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        if !ids.is_empty() {
            events.push(LiveInbound::ActionCancelled { call_ids: ids });
        }
    }

    if let Some(tool_call) = val.get("toolCall") {
        if let Some(fcs) = tool_call.get("functionCalls").and_then(Value::as_array) {
            for fc in fcs {
                let call_id = fc
                    .get("id")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let name = fc
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let args = fc.get("args").cloned().unwrap_or(Value::Null);
                match parse_action_call(&name, &args) {
                    Ok(action) => events.push(LiveInbound::ActionCall {
                        call_id,
                        name,
                        action,
                    }),
                    Err(err) => events.push(LiveInbound::Error(format!(
                        "Failed parsing Gemini toolCall '{name}': {err}"
                    ))),
                }
            }
        }
    }

    if let Some(sc) = val.get("serverContent") {
        if sc
            .get("interrupted")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            events.push(LiveInbound::Interrupted);
        }

        if let Some(interim) = sc
            .get("interimInputTranscription")
            .and_then(|t| t.get("text"))
            .and_then(Value::as_str)
        {
            if !interim.trim().is_empty() {
                events.push(LiveInbound::UserTranscript {
                    text: interim.to_string(),
                    is_final: false,
                });
            }
        }

        if let Some(inp) = sc
            .get("inputTranscription")
            .and_then(|t| t.get("text"))
            .and_then(Value::as_str)
        {
            if !inp.trim().is_empty() {
                events.push(LiveInbound::UserTranscript {
                    text: inp.to_string(),
                    is_final: true,
                });
            }
        }

        if let Some(out) = sc
            .get("outputTranscription")
            .and_then(|t| t.get("text"))
            .and_then(Value::as_str)
        {
            if !out.trim().is_empty() {
                events.push(LiveInbound::ModelTranscript {
                    text: out.to_string(),
                    is_final: false,
                });
            }
        }

        if let Some(parts) = sc
            .get("modelTurn")
            .and_then(|mt| mt.get("parts"))
            .and_then(Value::as_array)
        {
            for part in parts {
                if let Some(inline) = part.get("inlineData") {
                    let mime = inline
                        .get("mimeType")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    if mime.starts_with("audio/pcm") {
                        if let Some(b64) = inline.get("data").and_then(Value::as_str) {
                            if let Ok(pcm) = B64.decode(b64) {
                                events.push(LiveInbound::AudioPcm24k(pcm));
                            }
                        }
                    }
                }
            }
        }

        if sc
            .get("turnComplete")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            events.push(LiveInbound::TurnComplete);
        }
    }

    events
}

/// Run a live bidirectional Gemini Live WebSocket session until shutdown or error.
pub async fn run_gemini_live_transport(
    api_key: String,
    model: String,
    screen_w: u32,
    screen_h: u32,
    mut outbound_rx: mpsc::Receiver<LiveOutbound>,
    inbound_tx: mpsc::Sender<LiveInbound>,
) -> Result<(), String> {
    let url = format!("{GEMINI_LIVE_WS_BASE}?key={api_key}");
    let (ws_stream, _resp) = tokio_tungstenite::connect_async(&url)
        .await
        .map_err(|e| format!("Gemini Live WebSocket connect failed: {e}"))?;

    let (mut ws_write, mut ws_read) = ws_stream.split();

    // Send mandatory initial setup message
    let setup = build_gemini_setup_message(&model, screen_w, screen_h);
    ws_write
        .send(Message::Text(setup.to_string()))
        .await
        .map_err(|e| format!("Gemini Live setup send failed: {e}"))?;

    let mut reader_task = tokio::spawn(async move {
        while let Some(frame) = ws_read.next().await {
            match frame {
                Ok(Message::Text(txt)) => {
                    if let Ok(val) = serde_json::from_str::<Value>(&txt) {
                        for ev in decode_gemini_inbound(&val) {
                            if inbound_tx.send(ev).await.is_err() {
                                return Ok(());
                            }
                        }
                    }
                }
                Ok(Message::Binary(bin)) => {
                    if let Ok(txt) = String::from_utf8(bin) {
                        if let Ok(val) = serde_json::from_str::<Value>(&txt) {
                            for ev in decode_gemini_inbound(&val) {
                                if inbound_tx.send(ev).await.is_err() {
                                    return Ok(());
                                }
                            }
                        }
                    }
                }
                Ok(Message::Close(frame)) => {
                    let reason = frame
                        .map(|f| format!("code={} reason={}", f.code, f.reason))
                        .unwrap_or_else(|| "closed".to_string());
                    let _ = inbound_tx
                        .send(LiveInbound::Error(format!(
                            "Gemini Live stream closed ({reason})"
                        )))
                        .await;
                    return Ok(());
                }
                Ok(Message::Ping(_)) | Ok(Message::Pong(_)) | Ok(Message::Frame(_)) => {}
                Err(err) => {
                    let _ = inbound_tx
                        .send(LiveInbound::Error(format!("Gemini Live read error: {err}")))
                        .await;
                    return Err(format!("Gemini Live read error: {err}"));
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
                        if let Some(payload) = encode_gemini_outbound(&msg) {
                            if let Err(e) = ws_write.send(Message::Text(payload.to_string())).await {
                                writer_err = Some(format!("Gemini Live send failed: {e}"));
                                break;
                            }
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
    use crate::live::protocol::{SkydiveAction, SkydiveButton};

    #[test]
    fn builds_valid_v1beta_bidi_setup_with_uppercase_thinking_and_compression() {
        let setup = build_gemini_setup_message("gemini-live-1", 1920, 1080);
        assert_eq!(setup["setup"]["model"], "models/gemini-live-1");
        assert_eq!(
            setup["setup"]["generationConfig"]["thinkingConfig"]["thinkingLevel"],
            "MINIMAL"
        );
        assert_eq!(
            setup["setup"]["generationConfig"]["speechConfig"]["voiceConfig"]["prebuiltVoiceConfig"]
                ["voiceName"],
            "Fola"
        );
        assert!(setup["setup"]["contextWindowCompression"]["slidingWindow"].is_object());
        assert_eq!(
            setup["setup"]["tools"][0]["functionDeclarations"]
                .as_array()
                .unwrap()
                .len(),
            8
        );
    }

    #[test]
    fn encodes_video_audio_and_tool_response_cleanly() {
        let v = encode_gemini_outbound(&LiveOutbound::VideoFrameJpeg(vec![0xFF, 0xD8, 0xFF]))
            .unwrap();
        assert_eq!(v["realtimeInput"]["video"]["mimeType"], "image/jpeg");

        let a = encode_gemini_outbound(&LiveOutbound::AudioPcm16k(vec![0, 1, 2, 3])).unwrap();
        assert_eq!(
            a["realtimeInput"]["audio"]["mimeType"],
            "audio/pcm;rate=16000"
        );

        let tr = encode_gemini_outbound(&LiveOutbound::ToolResult {
            call_id: "fc-1".to_string(),
            name: "click".to_string(),
            ok: true,
            message: "Clicked".to_string(),
        })
        .unwrap();
        assert_eq!(tr["toolResponse"]["functionResponses"][0]["id"], "fc-1");
    }

    #[test]
    fn decodes_setup_complete_tool_calls_and_interruption() {
        let ready = decode_gemini_inbound(&json!({"setupComplete": {}}));
        assert!(matches!(ready.as_slice(), [LiveInbound::Ready]));

        let call = decode_gemini_inbound(&json!({
            "toolCall": {
                "functionCalls": [
                    {
                        "id": "call-42",
                        "name": "click",
                        "args": {"x": 420, "y": 310, "button": "left", "count": 1, "label": "Search"}
                    }
                ]
            }
        }));
        assert_eq!(call.len(), 1);
        match &call[0] {
            LiveInbound::ActionCall {
                call_id,
                name,
                action,
            } => {
                assert_eq!(call_id, "call-42");
                assert_eq!(name, "click");
                assert_eq!(
                    *action,
                    SkydiveAction::Click {
                        x: 420,
                        y: 310,
                        button: SkydiveButton::Left,
                        count: 1,
                        label: Some("Search".to_string()),
                    }
                );
            }
            other => panic!("Unexpected event: {other:?}"),
        }

        let interrupted = decode_gemini_inbound(&json!({
            "serverContent": {
                "interrupted": true,
                "inputTranscription": {"text": "wait open github instead"}
            }
        }));
        assert!(interrupted
            .iter()
            .any(|e| matches!(e, LiveInbound::Interrupted)));
        assert!(interrupted.iter().any(|e| matches!(
            e,
            LiveInbound::UserTranscript {
                is_final: true,
                ..
            }
        )));
    }
}
