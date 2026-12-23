# General Windows 11 — Autonomous Guidance

> **Guiding Principle:** Treat every note below as soft, adaptive heuristics for an autonomous reasoning agent—never as a rigid script. Always observe the current screen and UIA tree, verify each state transition, and adapt when layouts or dialogs differ.

## 1. Launching Apps from Anywhere (Including Empty Desktop)
- **Fastest universal flow:** Press `Win` -> wait ~300 ms for Windows Search to appear -> type the app's exact name (e.g., `FL Studio`, `Edge`, `Settings`) -> verify the top highlighted match -> press `Enter`.
- **Avoid brittle desktop-icon hunting:** Desktop icons move, hide behind windows, or differ per monitor DPI. Prefer `Win` Search or `Win+R` (Run dialog) for known executables (`cmd`, `notepad`, `wt`, `ms-settings:`).
- **Wait for cold starts:** Heavy apps (DAWs, IDEs, browsers) show splash screens before the main window responds. Watch foreground process/title changes before sending app hotkeys.

## 2. Window Focus, Snapping & Multi-Monitor Discipline
- **Confirm foreground focus first:** Before sending hotkeys or typing, verify `active_process_name` / `active_window_title` matches the intended app. Click a neutral title-bar area or use `Alt+Tab` if another window stole focus.
- **Clean spatial layout:** Use `Win+Up` to maximize dense workspaces; use `Win+Left` / `Win+Right` to tile two apps side by side for visual comparison or drag-and-drop; use `Win+D` only when you intentionally need the Desktop.
- **Popups & dialogs:** Standard Windows confirmation dialogs accept `Tab` / `Arrow` / `Enter` / `Esc`. Read dialog text carefully before dismissing—never blindly hit `Enter` on an unknown modal.

## 3. File Explorer & Open/Save Dialogs
- **Jump straight to paths:** Press `Ctrl+L` (or `Alt+D`) to focus the address bar in File Explorer or standard Open/Save file dialogs, type/paste the full path, and press `Enter`. This beats clicking through 5 nested folders.
- **Fast file ops:** `Ctrl+Shift+N` creates a new folder; `F2` renames the selected item; `Enter` opens; `Alt+Up` navigates to parent folder; `Ctrl+F` searches the current folder.
- **Prefer `shell_fs` tools when appropriate:** Creating folders, moving non-destructive working files, or inspecting directory listings via direct filesystem tools is faster and 0-token compared to GUI dragging.

## 4. Browser Navigation (Edge / Chrome / Firefox)
- **Keyboard-first flow:** `Ctrl+L` focuses the URL bar, `Ctrl+T` opens a new tab, `Ctrl+W` closes the current tab, `Ctrl+Shift+T` reopens an accidentally closed tab, `Ctrl+F` locates on-page text, `Ctrl+Tab` cycles tabs.
- **Prefer UIA / DOM channels:** When inspecting web pages or running parallel research tabs, use structured UIA/CDP channels whenever available so hardware mouse contention stays zero.

## 5. 0-Token-First Execution Order
1. **Direct tool / API / filesystem channel** (deterministic, zero vision cost).
2. **Windows UIA / keyboard shortcut** (exact bounds, immune to theme shifts).
3. **Visual 0–999 coordinate grounding** (for custom-drawn canvases, icons, or third-party panels).

## 6. Destructive & Privacy Safety Checks
Always classify the action as `DESTRUCTIVE` (pausing for explicit human approval) before:
- Permanently deleting files/folders (`Shift+Delete`, emptying Recycle Bin, `rm -rf`) or overwriting existing user documents/projects without backup.
- Sending messages, emails, social posts, or submitting external forms.
- Completing purchases, financial transfers, account deletions, or legal consent agreements.
- Changing Windows Defender, firewall, registry, startup services, or installing unverified executables.
- **Human-only gates:** Immediately pause and notify the user on Windows UAC prompts, CAPTCHAs, password managers, banking pages, or 2FA/login walls. Never read or transcribe sensitive credentials.
