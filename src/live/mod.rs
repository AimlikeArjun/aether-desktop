//! Aether v6.0 Continuous Skydive Live Stream Engine (`video` + `audio` + `actions`).
//!
//! Replaces the old turn-based screenshot-by-screenshot loop with a real-time bidirectional
//! WebSocket stream:
//! - Default (Free Tier): **Google Gemini Live 1** (`models/gemini-live-1`, `v1beta` `BidiGenerateContent`)
//! - Optional secondary: **OpenAI Realtime API** (`wss://api.openai.com/v1/realtime`)
//! - Zero-key fallback: **Antigravity MCP** (`Aether.exe --mcp`)

pub mod executor;
pub mod gemini;
pub mod openai;
pub mod protocol;
pub mod session;

pub use executor::{ActionExecutionResult, SkydiveExecutor};
pub use protocol::{LiveInbound, LiveOutbound, SkydiveAction, SkydiveButton};
pub use session::LiveStreamEngine;
