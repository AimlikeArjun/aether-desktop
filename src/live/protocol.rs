//! Provider-agnostic Skydive Live Stream action & wire event definitions for Aether v6.0.
//!
//! Replaces turn-based screenshot-by-screenshot computer use with a continuous bidirectional
//! stream of desktop video frames (`image/jpeg`), live voice audio (`16 kHz PCM16`),
//! real-time barge-in transcripts, and a lean Skydive action set (`0..999` normalized grid).

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

/// Mouse button for Skydive `click` actions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum SkydiveButton {
    #[default]
    Left,
    Right,
    Middle,
}

/// Lean, Skydive-style local action set executed on Windows by `Aether.exe`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SkydiveAction {
    MovePointer {
        x: u16,
        y: u16,
        #[serde(default)]
        label: Option<String>,
    },
    Click {
        x: u16,
        y: u16,
        #[serde(default)]
        button: SkydiveButton,
        #[serde(default = "default_click_count")]
        count: u8,
        #[serde(default)]
        label: Option<String>,
    },
    Drag {
        from_x: u16,
        from_y: u16,
        to_x: u16,
        to_y: u16,
        #[serde(default)]
        label: Option<String>,
    },
    TypeText {
        text: String,
        #[serde(default)]
        press_enter: bool,
    },
    PressKey {
        keys: String,
    },
    Scroll {
        x: u16,
        y: u16,
        #[serde(default)]
        dx: i32,
        #[serde(default)]
        dy: i32,
    },
    OpenApp {
        target: String,
        #[serde(default)]
        url: Option<String>,
    },
    Wait {
        ms: u32,
    },
    Done {
        summary: String,
    },
}

fn default_click_count() -> u8 {
    1
}

impl SkydiveAction {
    /// Short human-readable badge caption for the floating Liquid Glass cursor.
    pub fn short_label(&self) -> String {
        match self {
            SkydiveAction::MovePointer { x, y, label } => {
                label.clone().unwrap_or_else(|| format!("Move ({x},{y})"))
            }
            SkydiveAction::Click {
                x,
                y,
                button,
                count,
                label,
            } => {
                if let Some(l) = label {
                    return l.clone();
                }
                match (button, *count) {
                    (SkydiveButton::Right, _) => format!("Right Click ({x},{y})"),
                    (_, 2) => format!("Double Click ({x},{y})"),
                    _ => format!("Click ({x},{y})"),
                }
            }
            SkydiveAction::Drag {
                to_x, to_y, label, ..
            } => label
                .clone()
                .unwrap_or_else(|| format!("Drag -> ({to_x},{to_y})")),
            SkydiveAction::TypeText { text, .. } => {
                let preview: String = text.chars().take(18).collect();
                if text.chars().count() > 18 {
                    format!("Type \"{preview}…\"")
                } else {
                    format!("Type \"{preview}\"")
                }
            }
            SkydiveAction::PressKey { keys } => format!("Key {keys}"),
            SkydiveAction::Scroll { dy, .. } => {
                if *dy >= 0 {
                    "Scroll Up".to_string()
                } else {
                    "Scroll Down".to_string()
                }
            }
            SkydiveAction::OpenApp { target, .. } => format!("Open {target}"),
            SkydiveAction::Wait { ms } => format!("Wait {ms}ms"),
            SkydiveAction::Done { summary } => {
                let preview: String = summary.chars().take(24).collect();
                format!("Done: {preview}")
            }
        }
    }
}

/// Outbound real-time messages sent from `Aether.exe` to the live streaming model.
#[derive(Debug, Clone)]
pub enum LiveOutbound {
    VideoFrameJpeg(Vec<u8>),
    AudioPcm16k(Vec<u8>),
    TextInput(String),
    ToolResult {
        call_id: String,
        name: String,
        ok: bool,
        message: String,
    },
    Shutdown,
}

/// Inbound real-time events received from the live streaming model.
#[derive(Debug, Clone)]
pub enum LiveInbound {
    Ready,
    AudioPcm24k(Vec<u8>),
    UserTranscript {
        text: String,
        is_final: bool,
    },
    ModelTranscript {
        text: String,
        is_final: bool,
    },
    ActionCall {
        call_id: String,
        name: String,
        action: SkydiveAction,
    },
    ActionCancelled {
        call_ids: Vec<String>,
    },
    Interrupted,
    TurnComplete,
    GoAway,
    Error(String),
}

/// Build the canonical system instruction for Aether v6.0 Skydive Live Stream on Windows 11.
pub fn skydive_system_instruction(screen_w: u32, screen_h: u32) -> String {
    format!(
        "You are Aether Skydive, a real-time Windows 11 desktop agent receiving a continuous live video \
         feed of the user's screen ({screen_w}x{screen_h}) and a live voice stream.\n\
         COORDINATES: Every screen coordinate (x, y) uses a normalized 0..999 grid where (0,0) is top-left \
         and (999,999) is bottom-right. Target the center of UI elements accurately.\n\
         REAL-TIME EXECUTION:\n\
         - You see live desktop frames continuously — do NOT ask for screenshots.\n\
         - Start acting immediately when the user's intent is clear, even while they finish speaking.\n\
         - Issue concise tool calls (open_app, move_pointer, click, drag, type_text, press_key, scroll) \
           in rapid sequence until the goal is visibly complete on the live video feed, then call done().\n\
         - Prefer open_app for launching/focusing apps or opening URLs without duplicate windows.\n\
         - If the user speaks mid-task, immediately adapt or redirect to their new instruction.\n\
         - If the user moves their mouse (you will receive a user-yield notice), pause immediately and wait.\n\
         - For sensitive actions (sending emails/messages, deleting files, purchases, closing windows), \
           include the button's exact label in click(label=...) so Aether's safety gate pauses for review.\n\
         - Keep spoken responses ultra-brief (1 short phrase) so you never slow down execution."
    )
}

/// Shared JSON Schema declarations for the lean Skydive action set (used by both Gemini Live & OpenAI Realtime).
pub fn skydive_tool_specs() -> Vec<Value> {
    vec![
        json!({
            "name": "move_pointer",
            "description": "Move the Windows mouse cursor smoothly to normalized (x, y) in 0..999.",
            "parameters": {
                "type": "object",
                "properties": {
                    "x": { "type": "integer", "description": "Normalized X coordinate (0..999)" },
                    "y": { "type": "integer", "description": "Normalized Y coordinate (0..999)" },
                    "label": { "type": "string", "description": "Optional short UI target label" }
                },
                "required": ["x", "y"]
            }
        }),
        json!({
            "name": "click",
            "description": "Click at normalized (x, y) in 0..999. Set button='right' for context menu or count=2 for double click.",
            "parameters": {
                "type": "object",
                "properties": {
                    "x": { "type": "integer", "description": "Normalized X coordinate (0..999)" },
                    "y": { "type": "integer", "description": "Normalized Y coordinate (0..999)" },
                    "button": { "type": "string", "enum": ["left", "right", "middle"] },
                    "count": { "type": "integer", "description": "1 for single click, 2 for double click" },
                    "label": { "type": "string", "description": "Visible text/label of the target button or link" }
                },
                "required": ["x", "y"]
            }
        }),
        json!({
            "name": "drag",
            "description": "Drag with left mouse button from (from_x, from_y) to (to_x, to_y) in 0..999.",
            "parameters": {
                "type": "object",
                "properties": {
                    "from_x": { "type": "integer" },
                    "from_y": { "type": "integer" },
                    "to_x": { "type": "integer" },
                    "to_y": { "type": "integer" },
                    "label": { "type": "string" }
                },
                "required": ["from_x", "from_y", "to_x", "to_y"]
            }
        }),
        json!({
            "name": "type_text",
            "description": "Type Unicode text into the currently focused field, optionally pressing Enter.",
            "parameters": {
                "type": "object",
                "properties": {
                    "text": { "type": "string", "description": "Exact text to type" },
                    "press_enter": { "type": "boolean", "description": "Press Enter after typing" }
                },
                "required": ["text"]
            }
        }),
        json!({
            "name": "press_key",
            "description": "Press a key or keyboard shortcut chord like 'Enter', 'Tab', 'Escape', 'Ctrl+L', 'Ctrl+C', 'Alt+Tab'.",
            "parameters": {
                "type": "object",
                "properties": {
                    "keys": { "type": "string", "description": "Key name or '+'-separated hotkey chord" }
                },
                "required": ["keys"]
            }
        }),
        json!({
            "name": "scroll",
            "description": "Scroll mouse wheel at normalized (x, y). Negative dy scrolls down, positive dy scrolls up.",
            "parameters": {
                "type": "object",
                "properties": {
                    "x": { "type": "integer" },
                    "y": { "type": "integer" },
                    "dx": { "type": "integer", "description": "Horizontal scroll notches (default 0)" },
                    "dy": { "type": "integer", "description": "Vertical scroll notches (negative=down, positive=up)" }
                },
                "required": ["x", "y", "dy"]
            }
        }),
        json!({
            "name": "open_app",
            "description": "Focus an already-open Windows app or launch it cleanly (optionally navigating a browser URL without duplicates).",
            "parameters": {
                "type": "object",
                "properties": {
                    "target": { "type": "string", "description": "App name like 'chrome', 'notepad', 'explorer', 'code', 'terminal'" },
                    "url": { "type": "string", "description": "Optional URL to open in browser" }
                },
                "required": ["target"]
            }
        }),
        json!({
            "name": "done",
            "description": "Signal that the user's current request is complete on screen.",
            "parameters": {
                "type": "object",
                "properties": {
                    "summary": { "type": "string", "description": "Brief 1-sentence completion summary" }
                },
                "required": ["summary"]
            }
        }),
    ]
}

fn clamp_norm_u16(val: Option<&Value>, default: u16) -> u16 {
    let raw = match val {
        Some(Value::Number(n)) => n
            .as_i64()
            .or_else(|| n.as_f64().map(|f| f.round() as i64))
            .unwrap_or(default as i64),
        Some(Value::String(s)) => s.trim().parse::<f64>().map(|f| f.round() as i64).unwrap_or(default as i64),
        _ => default as i64,
    };
    raw.clamp(0, 999) as u16
}

/// Parse a provider tool/function call `(name, args)` into a typed [`SkydiveAction`].
pub fn parse_action_call(name: &str, args: &Value) -> Result<SkydiveAction, String> {
    let norm = name.trim().to_ascii_lowercase();
    match norm.as_str() {
        "move_pointer" | "move" => Ok(SkydiveAction::MovePointer {
            x: clamp_norm_u16(args.get("x"), 500),
            y: clamp_norm_u16(args.get("y"), 500),
            label: args
                .get("label")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned),
        }),
        "click" => {
            let button = match args
                .get("button")
                .and_then(Value::as_str)
                .unwrap_or("left")
                .to_ascii_lowercase()
                .as_str()
            {
                "right" => SkydiveButton::Right,
                "middle" => SkydiveButton::Middle,
                _ => SkydiveButton::Left,
            };
            let count = args
                .get("count")
                .and_then(Value::as_u64)
                .unwrap_or(1)
                .clamp(1, 3) as u8;
            Ok(SkydiveAction::Click {
                x: clamp_norm_u16(args.get("x"), 500),
                y: clamp_norm_u16(args.get("y"), 500),
                button,
                count,
                label: args
                    .get("label")
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned),
            })
        }
        "double_click" => Ok(SkydiveAction::Click {
            x: clamp_norm_u16(args.get("x"), 500),
            y: clamp_norm_u16(args.get("y"), 500),
            button: SkydiveButton::Left,
            count: 2,
            label: args
                .get("label")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned),
        }),
        "right_click" => Ok(SkydiveAction::Click {
            x: clamp_norm_u16(args.get("x"), 500),
            y: clamp_norm_u16(args.get("y"), 500),
            button: SkydiveButton::Right,
            count: 1,
            label: args
                .get("label")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned),
        }),
        "drag" => Ok(SkydiveAction::Drag {
            from_x: clamp_norm_u16(args.get("from_x"), 500),
            from_y: clamp_norm_u16(args.get("from_y"), 500),
            to_x: clamp_norm_u16(args.get("to_x"), 500),
            to_y: clamp_norm_u16(args.get("to_y"), 500),
            label: args
                .get("label")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned),
        }),
        "type_text" | "type" => {
            let text = args
                .get("text")
                .and_then(Value::as_str)
                .ok_or_else(|| "type_text requires string 'text'".to_string())?
                .to_string();
            let press_enter = args
                .get("press_enter")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            Ok(SkydiveAction::TypeText { text, press_enter })
        }
        "press_key" | "hotkey" | "key" => {
            let keys = if let Some(s) = args.get("keys").and_then(Value::as_str) {
                s.to_string()
            } else if let Some(arr) = args.get("keys").and_then(Value::as_array) {
                arr.iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join("+")
            } else if let Some(s) = args.get("key").and_then(Value::as_str) {
                s.to_string()
            } else {
                return Err("press_key requires 'keys'".to_string());
            };
            Ok(SkydiveAction::PressKey { keys })
        }
        "scroll" => Ok(SkydiveAction::Scroll {
            x: clamp_norm_u16(args.get("x"), 500),
            y: clamp_norm_u16(args.get("y"), 500),
            dx: args.get("dx").and_then(Value::as_i64).unwrap_or(0) as i32,
            dy: args.get("dy").and_then(Value::as_i64).unwrap_or(-3) as i32,
        }),
        "open_app" | "focus_or_open" => {
            let target = args
                .get("target")
                .or_else(|| args.get("app"))
                .and_then(Value::as_str)
                .ok_or_else(|| "open_app requires 'target'".to_string())?
                .to_string();
            let url = args
                .get("url")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned);
            Ok(SkydiveAction::OpenApp { target, url })
        }
        "wait" => {
            let ms = args
                .get("ms")
                .or_else(|| args.get("duration_ms"))
                .and_then(Value::as_u64)
                .unwrap_or(200)
                .clamp(20, 5000) as u32;
            Ok(SkydiveAction::Wait { ms })
        }
        "done" => {
            let summary = args
                .get("summary")
                .and_then(Value::as_str)
                .unwrap_or("Completed")
                .to_string();
            Ok(SkydiveAction::Done { summary })
        }
        other => Err(format!("Unknown Skydive action '{other}'")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_all_skydive_actions_and_clamps_coordinates() {
        let click = parse_action_call(
            "click",
            &json!({"x": 1200, "y": -5, "button": "right", "count": 2, "label": "Send"}),
        )
        .unwrap();
        assert_eq!(
            click,
            SkydiveAction::Click {
                x: 999,
                y: 0,
                button: SkydiveButton::Right,
                count: 2,
                label: Some("Send".to_string()),
            }
        );

        let key = parse_action_call("press_key", &json!({"keys": "Ctrl+L"})).unwrap();
        assert_eq!(
            key,
            SkydiveAction::PressKey {
                keys: "Ctrl+L".to_string()
            }
        );

        let scroll = parse_action_call("scroll", &json!({"x": 500, "y": 500, "dy": -5})).unwrap();
        assert_eq!(scroll.short_label(), "Scroll Down");

        let specs = skydive_tool_specs();
        assert_eq!(specs.len(), 8);
    }
}
