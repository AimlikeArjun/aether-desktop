//! Local Windows Skydive Action Executor for Aether v6.0.
//!
//! Executes the short Skydive action set (`move_pointer`, `click`, `drag`, `type_text`,
//! `press_key`, `scroll`, `open_app`, `wait`, `done`) directly via Aether's native Win32
//! `PhysicalInputArbiter`, 120fps Liquid Glass `PhysicsEngine`, `WindowController::focus_or_open`,
//! and the real-time `SafetyGate` / `ReviewGate`.

use std::sync::Arc;
use std::time::Duration;

use crate::config::ConfigStore;
use crate::live::protocol::{SkydiveAction, SkydiveButton};
use crate::memory::SessionMemory;
use crate::physics::SharedPhysics;
use crate::platform::{
    DesktopObserver, GlassEngineHandle, KillSwitch, MouseButton, PhysicalInputArbiter,
    WindowController,
};
use crate::protocol::{norm_to_px, CursorRole, CursorState, FocusOrOpenRequest, PaceMode};
use crate::safety::{
    evaluate_click_target, evaluate_hotkey, evaluate_text_input, ReviewGate, SafetyDecision,
    REVIEW_TIMEOUT,
};

/// Result of executing a single [`SkydiveAction`] on the local Windows machine.
#[derive(Debug, Clone)]
pub struct ActionExecutionResult {
    pub ok: bool,
    pub message: String,
    pub paused_for_user: bool,
}

/// Fast, single-cursor Windows action executor for Aether v6.0 Live Stream.
#[derive(Clone)]
pub struct SkydiveExecutor {
    pub config: ConfigStore,
    pub physics: SharedPhysics,
    pub arbiter: PhysicalInputArbiter,
    pub observer: DesktopObserver,
    pub memory: SessionMemory,
    pub kill_switch: Arc<KillSwitch>,
    pub glass: GlassEngineHandle,
    pub review_gate: ReviewGate,
}

impl SkydiveExecutor {
    /// Animate the single Skydive cursor (slot 0) to `(px, py)` cleanly using the user's pace.
    async fn glide_to(&self, px: f32, py: f32, label: &str) {
        let pace = self.config.pace();
        let wait_ms = {
            let mut eng = self.physics.lock().unwrap_or_else(|e| e.into_inner());
            eng.set_pace(pace);
            let snap = eng.snapshot_cursors();
            let docked = snap
                .first()
                .map(|c| matches!(c.state, CursorState::Docked | CursorState::Returning))
                .unwrap_or(true);
            if docked {
                eng.launch_cursor(
                    0,
                    px,
                    py,
                    CursorRole::Navigator,
                    Some("Skydive"),
                    Some(label),
                    None,
                );
                eng.recommended_launch_wait_ms(0).min(240)
            } else {
                eng.move_cursor_arc_to(0, px, py, Some(label));
                match pace {
                    PaceMode::Insane => 55,
                    PaceMode::Fast => 95,
                    PaceMode::Smooth => 165,
                }
            }
        };
        self.glass.wake();
        if wait_ms > 0 {
            let deadline = tokio::time::Instant::now() + Duration::from_millis(wait_ms);
            while tokio::time::Instant::now() < deadline {
                if self.kill_switch.is_tripped() || self.kill_switch.is_user_yielded() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(8)).await;
            }
        }
    }

    /// Check safety classification and, if sensitive, pause on `ReviewGate` until approved/denied.
    async fn check_safety(
        &self,
        action: &SkydiveAction,
        on_review_state: &(dyn Fn(bool) + Send + Sync),
    ) -> Result<(), String> {
        if !self.config.require_sensitive_review() {
            return Ok(());
        }

        let decision = match action {
            SkydiveAction::PressKey { keys } => evaluate_hotkey(keys),
            SkydiveAction::TypeText { text, .. } => {
                let fg_proc = self
                    .observer
                    .enumerate_windows()
                    .into_iter()
                    .find(|w| w.is_foreground)
                    .map(|w| w.process_name)
                    .unwrap_or_default();
                evaluate_text_input(text, &fg_proc)
            }
            SkydiveAction::Click { label, .. } => {
                let fg_title = self
                    .observer
                    .enumerate_windows()
                    .into_iter()
                    .find(|w| w.is_foreground)
                    .map(|w| w.title);
                evaluate_click_target(label.as_deref(), fg_title.as_deref())
            }
            _ => SafetyDecision::Allow,
        };

        match decision {
            SafetyDecision::Allow => Ok(()),
            SafetyDecision::RequireReview { reason, summary } => {
                self.glass
                    .set_status_toast(&format!("Review: {summary}"), 12_000);
                self.glass.wake();
                on_review_state(true);
                let approved = self
                    .review_gate
                    .request_approval(summary.clone(), reason.clone(), REVIEW_TIMEOUT)
                    .await;
                on_review_state(false);
                if approved {
                    self.glass.set_status_toast("Approved", 1800);
                    Ok(())
                } else {
                    self.glass.set_status_toast("Action Cancelled", 2200);
                    Err(format!(
                        "User denied or timed out sensitive action '{summary}' ({reason}). Do not retry without explicit user approval."
                    ))
                }
            }
        }
    }

    /// Execute one [`SkydiveAction`] immediately on the local Windows desktop.
    pub async fn execute(
        &self,
        action: &SkydiveAction,
        on_review_state: &(dyn Fn(bool) + Send + Sync),
    ) -> ActionExecutionResult {
        if self.kill_switch.is_tripped() {
            return ActionExecutionResult {
                ok: false,
                message: "Stopped by Esc×2 hardware kill switch".to_string(),
                paused_for_user: true,
            };
        }
        if self.kill_switch.is_user_yielded() {
            return ActionExecutionResult {
                ok: false,
                message: "User moved the physical mouse and took priority — paused".to_string(),
                paused_for_user: true,
            };
        }

        if let Err(denied) = self.check_safety(action, on_review_state).await {
            return ActionExecutionResult {
                ok: false,
                message: denied,
                paused_for_user: false,
            };
        }

        let (sw, sh, _) = self.arbiter.screen_metrics();
        let hold_ms = self.config.pace().click_hold_ms();
        let label = action.short_label();

        self.kill_switch.set_agents_active(true);

        let res: Result<String, String> = match action {
            SkydiveAction::MovePointer { x, y, .. } => {
                let (px, py) = norm_to_px(*x as f32, *y as f32, sw, sh);
                self.glide_to(px, py, &label).await;
                self.arbiter
                    .move_mouse_px(px, py)
                    .await
                    .map(|_| format!("Moved pointer to ({x},{y})"))
            }
            SkydiveAction::Click {
                x,
                y,
                button,
                count,
                ..
            } => {
                let (px, py) = norm_to_px(*x as f32, *y as f32, sw, sh);
                self.glide_to(px, py, &label).await;
                {
                    let mut eng = self.physics.lock().unwrap_or_else(|e| e.into_inner());
                    eng.trigger_click(0, Some((px, py)), Some(&label));
                }
                self.glass.wake();

                let mb = match button {
                    SkydiveButton::Left => MouseButton::Left,
                    SkydiveButton::Right => MouseButton::Right,
                    SkydiveButton::Middle => MouseButton::Middle,
                };
                if *count >= 2 && matches!(button, SkydiveButton::Left) {
                    self.arbiter
                        .double_click_px(px, py, hold_ms)
                        .await
                        .map(|_| format!("Double-clicked ({x},{y})"))
                } else {
                    self.arbiter
                        .click_px(px, py, mb, hold_ms)
                        .await
                        .map(|_| format!("Clicked ({x},{y})"))
                }
            }
            SkydiveAction::Drag {
                from_x,
                from_y,
                to_x,
                to_y,
                ..
            } => {
                let (fx, fy) = norm_to_px(*from_x as f32, *from_y as f32, sw, sh);
                let (tx, ty) = norm_to_px(*to_x as f32, *to_y as f32, sw, sh);
                self.glide_to(fx, fy, &label).await;
                {
                    let mut eng = self.physics.lock().unwrap_or_else(|e| e.into_inner());
                    eng.move_cursor_arc_to(0, tx, ty, Some(&label));
                }
                self.glass.wake();
                self.arbiter
                    .drag_px(fx, fy, tx, ty, 240)
                    .await
                    .map(|_| format!("Dragged ({from_x},{from_y}) -> ({to_x},{to_y})"))
            }
            SkydiveAction::TypeText { text, press_enter } => self
                .arbiter
                .type_text_unicode(text, false, *press_enter)
                .await
                .map(|_| format!("Typed {} chars", text.chars().count())),
            SkydiveAction::PressKey { keys } => {
                let parts: Vec<String> = keys
                    .split('+')
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect();
                if parts.len() > 1 {
                    self.arbiter
                        .hotkey(&parts)
                        .await
                        .map(|_| format!("Pressed hotkey {keys}"))
                } else if let Some(single) = parts.first() {
                    self.arbiter
                        .key_press(single, 1)
                        .await
                        .map(|_| format!("Pressed key {single}"))
                } else {
                    Err("Empty keys string".to_string())
                }
            }
            SkydiveAction::Scroll { x, y, dx, dy } => {
                let (px, py) = norm_to_px(*x as f32, *y as f32, sw, sh);
                self.glide_to(px, py, &label).await;
                self.arbiter
                    .scroll_px(Some((px, py)), *dy, *dx)
                    .await
                    .map(|_| format!("Scrolled (dx={dx}, dy={dy}) at ({x},{y})"))
            }
            SkydiveAction::OpenApp { target, url } => {
                let req = FocusOrOpenRequest {
                    app: target.clone(),
                    title_hint: None,
                    url: url.clone(),
                    args: Vec::new(),
                    launch_if_missing: true,
                };
                WindowController::focus_or_open(&req, &self.memory, &self.observer, &self.arbiter)
                    .await
                    .map(|r| {
                        if r.reused_existing {
                            format!("Focused existing {target}")
                        } else {
                            format!("Opened {target}")
                        }
                    })
            }
            SkydiveAction::Wait { ms } => {
                let capped = (*ms).min(3000);
                tokio::time::sleep(Duration::from_millis(capped as u64)).await;
                Ok(format!("Waited {capped}ms"))
            }
            SkydiveAction::Done { summary } => {
                {
                    let mut eng = self.physics.lock().unwrap_or_else(|e| e.into_inner());
                    eng.recall_all_to_dock();
                }
                self.glass.set_status_toast(summary, 2500);
                self.glass.wake();
                Ok(format!("Done: {summary}"))
            }
        };

        self.kill_switch.set_agents_active(false);

        match res {
            Ok(msg) => ActionExecutionResult {
                ok: true,
                message: msg,
                paused_for_user: false,
            },
            Err(err) => ActionExecutionResult {
                ok: false,
                message: err,
                paused_for_user: self.kill_switch.is_tripped()
                    || self.kill_switch.is_user_yielded(),
            },
        }
    }
}
