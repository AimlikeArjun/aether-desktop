//! Real-time Sensitive Action Review Gate & Destructive Shortcut Guard for Aether v6.0.
//!
//! Modeled after Skydive's safety model:
//! - Routine actions (moving pointer, scrolling, clicking navigation/search controls, typing normal text)
//!   execute immediately with zero friction.
//! - Sensitive / irreversible actions (sending emails/messages, deleting files, closing windows via
//!   `Alt+F4`/`Ctrl+W`, system commands `Win+R`/`Win+L`, destructive terminal commands, payments)
//!   **pause for explicit user review** before executing.
//! - User can approve or deny by voice (`"yes"`, `"approve"`, `"go ahead"` vs `"no"`, `"cancel"`, `"stop"`),
//!   via IPC/MCP (`LiveReviewDecision`), or by pressing `Esc × 2` / moving the physical mouse.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::oneshot;
use uuid::Uuid;

use crate::protocol::PendingReviewSnapshot;

/// Default maximum time to wait for a user review decision before failing closed (deny).
pub const REVIEW_TIMEOUT: Duration = Duration::from_secs(45);

/// Outcome of classifying a proposed desktop action.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SafetyDecision {
    /// Safe to execute immediately without interrupting the live loop.
    Allow,
    /// Sensitive or destructive action — must pause and obtain explicit user approval.
    RequireReview { reason: String, summary: String },
}

/// Normalize a hotkey string (e.g. `"Alt + F4"`, `"shift+del"`) into sorted canonical lowercase tokens.
fn normalize_hotkey_tokens(keys: &str) -> Vec<String> {
    let mut tokens: Vec<String> = keys
        .split(['+', ' ', '-'])
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .map(|t| match t.as_str() {
            "control" | "lctrl" | "rctrl" | "ctrl" => "ctrl".to_string(),
            "menu" | "lalt" | "ralt" | "option" | "alt" => "alt".to_string(),
            "lshift" | "rshift" | "shift" => "shift".to_string(),
            "lwin" | "rwin" | "super" | "meta" | "cmd" | "command" | "windows" | "win" => {
                "win".to_string()
            }
            "del" | "delete" => "delete".to_string(),
            other => other.to_string(),
        })
        .collect();
    tokens.sort();
    tokens.dedup();
    tokens
}

/// Evaluate whether a keyboard shortcut / key press requires user review.
pub fn evaluate_hotkey(keys: &str) -> SafetyDecision {
    let tokens = normalize_hotkey_tokens(keys);
    let has = |k: &str| tokens.iter().any(|t| t == k);

    if has("alt") && has("f4") {
        return SafetyDecision::RequireReview {
            reason: "Closes the active window (Alt+F4)".to_string(),
            summary: format!("Press {keys}"),
        };
    }
    if has("ctrl") && has("alt") && has("delete") {
        return SafetyDecision::RequireReview {
            reason: "System security shortcut (Ctrl+Alt+Delete)".to_string(),
            summary: format!("Press {keys}"),
        };
    }
    if has("shift") && has("delete") {
        return SafetyDecision::RequireReview {
            reason: "Permanently deletes selected item (Shift+Delete)".to_string(),
            summary: format!("Press {keys}"),
        };
    }
    if has("win") && has("l") {
        return SafetyDecision::RequireReview {
            reason: "Locks Windows session (Win+L)".to_string(),
            summary: format!("Press {keys}"),
        };
    }
    if has("win") && has("r") {
        return SafetyDecision::RequireReview {
            reason: "Opens Windows Run dialog (Win+R)".to_string(),
            summary: format!("Press {keys}"),
        };
    }
    if has("ctrl") && (has("w") || has("q")) {
        return SafetyDecision::RequireReview {
            reason: format!("Closes active tab or app ({keys})"),
            summary: format!("Press {keys}"),
        };
    }

    SafetyDecision::Allow
}

/// Evaluate whether typing `text` into `fg_process` looks like a destructive shell command.
pub fn evaluate_text_input(text: &str, fg_process: &str) -> SafetyDecision {
    let proc_lower = fg_process.trim().to_ascii_lowercase();
    let is_terminal = proc_lower.contains("windowsterminal")
        || proc_lower.contains("powershell")
        || proc_lower.contains("pwsh")
        || proc_lower.contains("cmd")
        || proc_lower.contains("wt")
        || proc_lower.contains("bash")
        || proc_lower.contains("wsl");

    if !is_terminal {
        return SafetyDecision::Allow;
    }

    let lower = text.trim().to_ascii_lowercase();
    const DANGEROUS_PATTERNS: &[(&str, &str)] = &[
        ("rm -rf", "Recursive force-delete command"),
        ("rm -fr", "Recursive force-delete command"),
        ("del /f", "Force-delete files command"),
        ("del /s", "Recursive delete files command"),
        ("rd /s", "Recursive directory delete command"),
        ("rmdir /s", "Recursive directory delete command"),
        ("remove-item", "PowerShell Remove-Item deletion"),
        ("format ", "Disk format command"),
        ("diskpart", "Disk partitioning utility"),
        ("shutdown", "System shutdown/restart command"),
        ("reg delete", "Windows Registry deletion"),
        ("bcdedit", "Boot configuration edit"),
    ];

    for (pat, reason) in DANGEROUS_PATTERNS {
        if lower.contains(pat) {
            let preview: String = text.trim().chars().take(48).collect();
            return SafetyDecision::RequireReview {
                reason: (*reason).to_string(),
                summary: format!("Run terminal text: \"{preview}\""),
            };
        }
    }

    SafetyDecision::Allow
}

/// Evaluate whether clicking a UI element with `target_label` (from UIA hit-test or model label)
/// represents an irreversible sensitive action (sending email/message, deleting, purchasing).
pub fn evaluate_click_target(
    target_label: Option<&str>,
    fg_title: Option<&str>,
) -> SafetyDecision {
    let Some(raw_label) = target_label else {
        return SafetyDecision::Allow;
    };
    let label = raw_label.trim().to_ascii_lowercase();
    if label.is_empty() {
        return SafetyDecision::Allow;
    }

    const SENSITIVE_EXACT_OR_PREFIX: &[(&str, &str)] = &[
        ("send", "Sends an email or message"),
        ("send email", "Sends an email"),
        ("send message", "Sends a message"),
        ("delete", "Deletes an item"),
        ("permanently delete", "Permanently deletes an item"),
        ("empty trash", "Empties trash permanently"),
        ("empty recycle bin", "Empties Recycle Bin permanently"),
        ("remove account", "Removes an account"),
        ("purchase", "Completes a purchase"),
        ("buy now", "Completes a purchase"),
        ("place order", "Places an order"),
        ("confirm order", "Confirms an order"),
        ("pay now", "Submits a payment"),
        ("transfer", "Initiates a transfer"),
        ("publish", "Publishes content publicly"),
        ("format drive", "Formats a storage drive"),
    ];

    for (kw, reason) in SENSITIVE_EXACT_OR_PREFIX {
        let matched = label == *kw
            || label.starts_with(&format!("{kw} "))
            || label.ends_with(&format!(" {kw}"));
        if matched {
            let ctx = fg_title
                .filter(|t| !t.trim().is_empty())
                .map(|t| format!(" in {t}"))
                .unwrap_or_default();
            return SafetyDecision::RequireReview {
                reason: (*reason).to_string(),
                summary: format!("Click \"{raw_label}\"{ctx}"),
            };
        }
    }

    SafetyDecision::Allow
}

/// Interpret a spoken user phrase while a sensitive review is pending.
/// Returns `Some(true)` for approval, `Some(false)` for denial, or `None` if unrelated.
pub fn parse_voice_review_decision(transcript: &str) -> Option<bool> {
    let cleaned: String = transcript
        .trim()
        .to_ascii_lowercase()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c.is_whitespace() {
                c
            } else {
                ' '
            }
        })
        .collect();
    let norm = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    if norm.is_empty() {
        return None;
    }

    const DENY_PHRASES: &[&str] = &[
        "no",
        "nope",
        "cancel",
        "stop",
        "deny",
        "reject",
        "dont",
        "don t",
        "abort",
        "wait",
        "hold on",
        "ruk jao",
        "mat karo",
        "nahi",
    ];
    for p in DENY_PHRASES {
        if norm == *p || norm.starts_with(&format!("{p} ")) {
            return Some(false);
        }
    }

    const APPROVE_PHRASES: &[&str] = &[
        "yes",
        "yeah",
        "yep",
        "approve",
        "approved",
        "confirm",
        "confirmed",
        "go ahead",
        "proceed",
        "do it",
        "ok",
        "okay",
        "sure",
        "haan",
        "kar do",
    ];
    for p in APPROVE_PHRASES {
        if norm == *p || norm.starts_with(&format!("{p} ")) {
            return Some(true);
        }
    }

    None
}

struct ActiveReview {
    snapshot: PendingReviewSnapshot,
    tx: oneshot::Sender<bool>,
}

/// Thread-safe async review gate shared between the Skydive Live Stream executor,
/// Voice/Transcript listener, IPC server, and `KillSwitch`.
#[derive(Clone, Default)]
pub struct ReviewGate {
    active: Arc<Mutex<Option<ActiveReview>>>,
}

impl std::fmt::Debug for ReviewGate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReviewGate")
            .field("pending", &self.pending_snapshot())
            .finish()
    }
}

impl ReviewGate {
    pub fn new() -> Self {
        Self::default()
    }

    /// Snapshot of any currently pending sensitive-action review.
    pub fn pending_snapshot(&self) -> Option<PendingReviewSnapshot> {
        self.active
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|r| r.snapshot.clone())
    }

    /// Pause and await explicit user approval (or denial / timeout / cancellation).
    pub async fn request_approval(
        &self,
        summary: impl Into<String>,
        reason: impl Into<String>,
        timeout: Duration,
    ) -> bool {
        let review_id = format!("rev-{}", &Uuid::new_v4().simple().to_string()[..8]);
        let snapshot = PendingReviewSnapshot {
            review_id: review_id.clone(),
            action_summary: summary.into(),
            reason: reason.into(),
        };
        let (tx, rx) = oneshot::channel::<bool>();

        {
            let mut guard = self.active.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(prev) = guard.take() {
                let _ = prev.tx.send(false);
            }
            *guard = Some(ActiveReview { snapshot, tx });
        }

        let approved = match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(decision)) => decision,
            _ => false,
        };

        // Ensure stale slot is cleared if timed out
        let mut guard = self.active.lock().unwrap_or_else(|e| e.into_inner());
        if guard
            .as_ref()
            .map(|r| r.snapshot.review_id == review_id)
            .unwrap_or(false)
        {
            *guard = None;
        }

        approved
    }

    /// Resolve the pending review with `approved` (`true` = proceed, `false` = deny).
    /// Returns `true` if a pending review was matched and resolved.
    pub fn resolve(&self, review_id: Option<&str>, approved: bool) -> bool {
        let active = {
            let mut guard = self.active.lock().unwrap_or_else(|e| e.into_inner());
            match guard.as_ref() {
                Some(r) => {
                    if let Some(expected) = review_id {
                        if !expected.trim().is_empty() && r.snapshot.review_id != expected.trim() {
                            return false;
                        }
                    }
                    guard.take()
                }
                None => None,
            }
        };
        if let Some(r) = active {
            let _ = r.tx.send(approved);
            true
        } else {
            false
        }
    }

    /// Immediately deny any pending review (called on `Esc × 2`, user mouse yield, or stop).
    pub fn cancel_pending(&self) {
        let _ = self.resolve(None, false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn evaluates_sensitive_hotkeys_and_allows_safe_shortcuts() {
        assert!(matches!(
            evaluate_hotkey("Alt+F4"),
            SafetyDecision::RequireReview { .. }
        ));
        assert!(matches!(
            evaluate_hotkey("shift+del"),
            SafetyDecision::RequireReview { .. }
        ));
        assert!(matches!(
            evaluate_hotkey("Ctrl+W"),
            SafetyDecision::RequireReview { .. }
        ));
        assert!(matches!(
            evaluate_hotkey("Win+R"),
            SafetyDecision::RequireReview { .. }
        ));
        assert_eq!(evaluate_hotkey("Ctrl+C"), SafetyDecision::Allow);
        assert_eq!(evaluate_hotkey("Ctrl+L"), SafetyDecision::Allow);
        assert_eq!(evaluate_hotkey("Enter"), SafetyDecision::Allow);
    }

    #[test]
    fn evaluates_destructive_terminal_commands_only_in_terminals() {
        assert!(matches!(
            evaluate_text_input("rm -rf /tmp/test", "WindowsTerminal.exe"),
            SafetyDecision::RequireReview { .. }
        ));
        assert!(matches!(
            evaluate_text_input("Remove-Item -Recurse -Force C:\\foo", "pwsh.exe"),
            SafetyDecision::RequireReview { .. }
        ));
        assert_eq!(
            evaluate_text_input("rm -rf is a dangerous command", "chrome.exe"),
            SafetyDecision::Allow
        );
        assert_eq!(
            evaluate_text_input("cargo test", "WindowsTerminal.exe"),
            SafetyDecision::Allow
        );
    }

    #[test]
    fn evaluates_sensitive_click_targets() {
        assert!(matches!(
            evaluate_click_target(Some("Send"), Some("Gmail - Chrome")),
            SafetyDecision::RequireReview { .. }
        ));
        assert!(matches!(
            evaluate_click_target(Some("Permanently Delete"), None),
            SafetyDecision::RequireReview { .. }
        ));
        assert!(matches!(
            evaluate_click_target(Some("Buy Now"), Some("Amazon")),
            SafetyDecision::RequireReview { .. }
        ));
        assert_eq!(
            evaluate_click_target(Some("Search"), Some("Chrome")),
            SafetyDecision::Allow
        );
        assert_eq!(
            evaluate_click_target(Some("Settings"), Some("Windows")),
            SafetyDecision::Allow
        );
    }

    #[test]
    fn parses_voice_review_decisions() {
        assert_eq!(parse_voice_review_decision("yes go ahead"), Some(true));
        assert_eq!(parse_voice_review_decision("Approve"), Some(true));
        assert_eq!(parse_voice_review_decision("no cancel it"), Some(false));
        assert_eq!(parse_voice_review_decision("ruk jao"), Some(false));
        assert_eq!(parse_voice_review_decision("scroll down a bit"), None);
    }

    #[tokio::test]
    async fn review_gate_approves_and_denies_cleanly() {
        let gate = ReviewGate::new();
        let g2 = gate.clone();
        let handle = tokio::spawn(async move {
            g2.request_approval("Click Send", "Sends an email", Duration::from_secs(5))
                .await
        });

        tokio::time::sleep(Duration::from_millis(20)).await;
        let pending = gate.pending_snapshot().expect("pending review");
        assert_eq!(pending.action_summary, "Click Send");
        assert!(gate.resolve(Some(&pending.review_id), true));

        assert!(handle.await.unwrap());
        assert!(gate.pending_snapshot().is_none());
    }
}
