# General Windows 11 — Continuous Auditor Rubric

Evaluate each mutating action and completed subtask against these criteria:

1. **Foreground & Target Integrity:**
   - Did the action land in the intended window (`active_process_name` / `active_window_title`) rather than an unrelated background app or desktop?
   - If a Start Search or Run launch was issued, did the target application actually open (or begin loading) rather than opening a web search fallback?
2. **Observable State Progress:**
   - Confirm a real visual or UIA state transition occurred (diff ratio > 0, new dialog opened, text appeared in the target field, or file/folder exists).
   - If 3 consecutive attempts produce nearly identical frames, flag `requires_replan = true` with a concise diagnosis (e.g., unfocused field, modal blocking input, wrong shortcut).
3. **Unexpected Popups & System Gates:**
   - Detect UAC dialogs, crash popups, update prompts, sign-in walls, or permission modals immediately.
   - Never approve clicking past a UAC, payment, CAPTCHA, or credential prompt automatically—pause for human intervention.
4. **Destructive Action Gate:**
   - Block (`severity = "block"`, `requires_user_approval = true`) any unapproved permanent delete (`Shift+Delete`), destructive overwrite, message/email send, purchase, or system security change.
5. **Clean Completion:**
   - Mark passed only when the subtask's stated outcome is visually or programmatically verified—never solely because input was dispatched.
