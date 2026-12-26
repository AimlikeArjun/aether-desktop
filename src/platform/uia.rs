//! Windows top-level window enumeration (`EnumWindows`), COM UI Automation (`IUIAutomation`)
//! element extraction, and unified `DesktopObserver` perception pipeline for Aether v3.0.
//!
//! Compiles cleanly on both Windows (`#[cfg(windows)]` with `windows = 0.58`) and
//! Linux/macOS (`#[cfg(not(windows))]`) with deterministic mock desktop state for tests.

use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine;
use chrono::Utc;

use crate::memory::SessionMemory;
use crate::platform::capture::{
    capture_screen_jpeg, primary_screen_metrics, DEFAULT_JPEG_QUALITY, DEFAULT_MAX_WIDTH,
};
use crate::protocol::{
    format_uia_compact_table, FlStatus, ObserveRequest, ObserveResult, UiElement, WindowInfo,
};

/// Default maximum number of UI Automation controls returned per observation.
pub const DEFAULT_MAX_UIA_ELEMENTS: usize = 120;

/// Enumerate all visible top-level desktop windows with process names, titles, rects,
/// foreground/minimized/maximized flags, and normalized `0..=999` centers.
pub fn list_open_windows() -> Vec<WindowInfo> {
    #[cfg(windows)]
    {
        win_uia::list_open_windows_win32()
    }

    #[cfg(not(windows))]
    {
        mock_uia::list_mock_windows()
    }
}

/// Inspect interactive UI Automation controls of the current foreground window,
/// normalized to Aether's `0..=999` screen grid.
///
/// Runs inside MTA COM with a hard timeout/fallback so a frozen window can never hang Aether.
pub fn inspect_foreground_uia(max_elements: usize) -> Vec<UiElement> {
    let limit = max_elements.clamp(1, 500);

    #[cfg(windows)]
    {
        win_uia::inspect_foreground_uia_with_timeout(limit)
    }

    #[cfg(not(windows))]
    {
        mock_uia::mock_uia_elements(limit)
    }
}

/// Zero-token UIA + top-level window enumerator + fast JPEG screen capture observer.
#[derive(Clone, Default)]
pub struct DesktopObserver;

impl DesktopObserver {
    /// Construct a new `DesktopObserver`.
    pub fn new() -> Self {
        Self
    }

    /// Enumerate live visible top-level windows.
    pub fn enumerate_windows(&self) -> Vec<WindowInfo> {
        list_open_windows()
    }

    /// Inspect interactive UIA controls of the foreground window.
    pub fn inspect_uia(&self, max_elements: usize) -> Vec<UiElement> {
        inspect_foreground_uia(max_elements)
    }

    /// Run a full perception pass (`aether_observe`):
    /// captures screenshot JPEG (optional), enumerates live windows, reconciles `SessionMemory`,
    /// extracts foreground UIA controls (optional), and packages an `ObserveResult`.
    pub fn observe(
        &self,
        req: &ObserveRequest,
        memory: &SessionMemory,
        fl_status: Option<FlStatus>,
    ) -> Result<ObserveResult, String> {
        let (screen_width, screen_height, dpi_scale) = primary_screen_metrics();

        let live_windows = self.enumerate_windows();
        memory.reconcile_open_windows(&live_windows);

        if let Some(ref fl) = fl_status {
            memory.sync_fl_status(fl);
        }

        let foreground_window = live_windows
            .iter()
            .find(|w| w.is_foreground)
            .cloned()
            .or_else(|| live_windows.first().cloned());

        let open_windows = if req.include_windows {
            live_windows
        } else {
            Vec::new()
        };

        let screenshot_jpeg_base64 = if req.include_screenshot {
            let max_w = req.max_width.or(Some(DEFAULT_MAX_WIDTH));
            let quality = req.jpeg_quality.or(Some(DEFAULT_JPEG_QUALITY));
            let (jpeg_bytes, _w, _h, _left, _top) = capture_screen_jpeg(max_w, quality)?;
            Some(BASE64_STANDARD.encode(&jpeg_bytes))
        } else {
            None
        };

        let uia_elements = if req.include_uia {
            let max_el = req.max_uia_elements.unwrap_or(DEFAULT_MAX_UIA_ELEMENTS);
            inspect_foreground_uia(max_el)
        } else {
            Vec::new()
        };
        let uia_compact_table = format_uia_compact_table(&uia_elements);
        let session_memory = memory.snapshot();

        Ok(ObserveResult {
            timestamp_utc: Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string(),
            screen_width,
            screen_height,
            dpi_scale,
            coord_grid: "0..999 normalized".to_string(),
            screenshot_jpeg_base64,
            screenshot_mime: "image/jpeg".to_string(),
            foreground_window,
            open_windows,
            uia_elements,
            uia_compact_table,
            fl_status,
            session_memory,
        })
    }
}

#[cfg(not(windows))]
pub(crate) mod mock_uia {
    use std::sync::{Mutex, OnceLock};

    use crate::protocol::{px_to_norm, ScreenRect, UiElement, WindowInfo};

    fn default_mock_windows() -> Vec<WindowInfo> {
        vec![
            WindowInfo {
                hwnd: 0x1001,
                pid: 4200,
                process_name: "chrome.exe".to_string(),
                title: "Antigravity Workspace - Google Chrome".to_string(),
                class_name: "Chrome_WidgetWin_1".to_string(),
                is_foreground: true,
                is_minimized: false,
                is_maximized: true,
                rect: ScreenRect {
                    left: 0,
                    top: 0,
                    right: 1920,
                    bottom: 1040,
                },
                norm_center: [500, 481],
            },
            WindowInfo {
                hwnd: 0x1002,
                pid: 8840,
                process_name: "FL64.exe".to_string(),
                title: "dark_trap.flp - FL Studio 2024".to_string(),
                class_name: "TFruityLoopsMainForm".to_string(),
                is_foreground: false,
                is_minimized: false,
                is_maximized: true,
                rect: ScreenRect {
                    left: 0,
                    top: 0,
                    right: 1920,
                    bottom: 1040,
                },
                norm_center: [500, 481],
            },
            WindowInfo {
                hwnd: 0x1003,
                pid: 5120,
                process_name: "Code.exe".to_string(),
                title: "aether - Visual Studio Code".to_string(),
                class_name: "Chrome_WidgetWin_1".to_string(),
                is_foreground: false,
                is_minimized: false,
                is_maximized: false,
                rect: ScreenRect {
                    left: 80,
                    top: 60,
                    right: 1720,
                    bottom: 980,
                },
                norm_center: [469, 481],
            },
            WindowInfo {
                hwnd: 0x1004,
                pid: 1200,
                process_name: "explorer.exe".to_string(),
                title: "Desktop".to_string(),
                class_name: "Progman".to_string(),
                is_foreground: false,
                is_minimized: false,
                is_maximized: true,
                rect: ScreenRect {
                    left: 0,
                    top: 0,
                    right: 1920,
                    bottom: 1080,
                },
                norm_center: [500, 500],
            },
        ]
    }

    fn mock_store() -> &'static Mutex<Vec<WindowInfo>> {
        static STORE: OnceLock<Mutex<Vec<WindowInfo>>> = OnceLock::new();
        STORE.get_or_init(|| Mutex::new(default_mock_windows()))
    }

    pub fn list_mock_windows() -> Vec<WindowInfo> {
        let mut wins = mock_store()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        wins.sort_by_key(|w| !w.is_foreground);
        wins
    }

    pub fn focus_mock_window(hwnd: u64) -> Option<WindowInfo> {
        let mut store = mock_store().lock().unwrap_or_else(|e| e.into_inner());
        let mut found = None;
        for w in store.iter_mut() {
            if w.hwnd == hwnd {
                w.is_foreground = true;
                w.is_minimized = false;
                found = Some(w.clone());
            } else {
                w.is_foreground = false;
            }
        }
        found
    }

    pub fn spawn_mock_window(process_name: String, title: String) -> WindowInfo {
        let mut store = mock_store().lock().unwrap_or_else(|e| e.into_inner());
        for w in store.iter_mut() {
            w.is_foreground = false;
        }
        let next_hwnd = store.iter().map(|w| w.hwnd).max().unwrap_or(0x2000) + 1;
        let next_pid = store.iter().map(|w| w.pid).max().unwrap_or(9000) + 17;
        let rect = ScreenRect {
            left: 120,
            top: 80,
            right: 1680,
            bottom: 960,
        };
        let (cx, cy) = rect.center_px();
        let (nx, ny) = px_to_norm(cx, cy, 1920, 1080);
        let win = WindowInfo {
            hwnd: next_hwnd,
            pid: next_pid,
            process_name,
            title,
            class_name: "MockAppWindow".to_string(),
            is_foreground: true,
            is_minimized: false,
            is_maximized: false,
            rect,
            norm_center: [nx, ny],
        };
        store.push(win.clone());
        win
    }

    pub fn mock_uia_elements(max_elements: usize) -> Vec<UiElement> {
        let fg = list_mock_windows()
            .into_iter()
            .find(|w| w.is_foreground)
            .map(|w| w.title)
            .unwrap_or_else(|| "Google Chrome".to_string());

        let mut elements = vec![
            UiElement {
                id: 0,
                name: "Address and search bar".to_string(),
                control_type: "Edit".to_string(),
                automation_id: "OmniboxViewViews".to_string(),
                value: Some("https://antigravity.google".to_string()),
                norm_x: 420,
                norm_y: 52,
                rect: ScreenRect {
                    left: 240,
                    top: 40,
                    right: 1380,
                    bottom: 72,
                },
                is_enabled: true,
                is_focused: true,
                window_title: fg.clone(),
            },
            UiElement {
                id: 1,
                name: "New Tab".to_string(),
                control_type: "Button".to_string(),
                automation_id: "NewTabButton".to_string(),
                value: None,
                norm_x: 220,
                norm_y: 18,
                rect: ScreenRect {
                    left: 406,
                    top: 6,
                    right: 438,
                    bottom: 34,
                },
                is_enabled: true,
                is_focused: false,
                window_title: fg.clone(),
            },
            UiElement {
                id: 2,
                name: "Back".to_string(),
                control_type: "Button".to_string(),
                automation_id: "BackButton".to_string(),
                value: None,
                norm_x: 18,
                norm_y: 52,
                rect: ScreenRect {
                    left: 16,
                    top: 40,
                    right: 52,
                    bottom: 72,
                },
                is_enabled: true,
                is_focused: false,
                window_title: fg.clone(),
            },
            UiElement {
                id: 3,
                name: "Reload".to_string(),
                control_type: "Button".to_string(),
                automation_id: "ReloadButton".to_string(),
                value: None,
                norm_x: 68,
                norm_y: 52,
                rect: ScreenRect {
                    left: 112,
                    top: 40,
                    right: 148,
                    bottom: 72,
                },
                is_enabled: true,
                is_focused: false,
                window_title: fg.clone(),
            },
            UiElement {
                id: 4,
                name: "Search".to_string(),
                control_type: "Edit".to_string(),
                automation_id: "searchInput".to_string(),
                value: Some(String::new()),
                norm_x: 500,
                norm_y: 360,
                rect: ScreenRect {
                    left: 640,
                    top: 360,
                    right: 1280,
                    bottom: 416,
                },
                is_enabled: true,
                is_focused: false,
                window_title: fg,
            },
        ];
        elements.truncate(max_elements);
        elements
    }
}

#[cfg(windows)]
mod win_uia {
    use std::collections::{HashSet, VecDeque};
    use std::path::Path;
    use std::sync::mpsc;
    use std::thread;
    use std::time::{Duration, Instant};

    use windows::core::{Interface, PWSTR};
    use windows::Win32::Foundation::{CloseHandle, BOOL, HWND, LPARAM, RECT, S_FALSE, S_OK};
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
    };
    use windows::Win32::System::Threading::{
        OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
        PROCESS_QUERY_LIMITED_INFORMATION,
    };
    use windows::Win32::UI::Accessibility::{
        CUIAutomation, IUIAutomation, IUIAutomationElement, IUIAutomationValuePattern,
        UIA_ButtonControlTypeId, UIA_CheckBoxControlTypeId, UIA_ComboBoxControlTypeId,
        UIA_CONTROLTYPE_ID, UIA_CustomControlTypeId, UIA_DataItemControlTypeId,
        UIA_DocumentControlTypeId, UIA_EditControlTypeId, UIA_HyperlinkControlTypeId,
        UIA_ListItemControlTypeId, UIA_MenuBarControlTypeId, UIA_MenuControlTypeId,
        UIA_MenuItemControlTypeId, UIA_RadioButtonControlTypeId, UIA_SliderControlTypeId,
        UIA_SpinnerControlTypeId, UIA_SplitButtonControlTypeId, UIA_TabItemControlTypeId,
        UIA_TextControlTypeId, UIA_ToolBarControlTypeId, UIA_TreeItemControlTypeId,
        UIA_ValuePatternId,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetClassNameW, GetForegroundWindow, GetWindow, GetWindowLongW, GetWindowRect,
        GetWindowTextW, GetWindowThreadProcessId, IsIconic, IsWindowVisible, IsZoomed,
        GWL_EXSTYLE, GW_OWNER, WS_EX_TOOLWINDOW,
    };

    use crate::platform::capture::primary_screen_metrics;
    use crate::protocol::{px_to_norm, ScreenRect, UiElement, WindowInfo};

    struct EnumState {
        fg_hwnd: HWND,
        screen_w: u32,
        screen_h: u32,
        windows: Vec<WindowInfo>,
    }

    fn query_process_basename(pid: u32) -> String {
        if pid == 0 {
            return String::new();
        }
        unsafe {
            let Ok(handle) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, BOOL(0), pid) else {
                return String::new();
            };
            let mut buf = [0u16; 520];
            let mut size = buf.len() as u32;
            let ok = QueryFullProcessImageNameW(
                handle,
                PROCESS_NAME_WIN32,
                PWSTR(buf.as_mut_ptr()),
                &mut size,
            )
            .is_ok();
            let _ = CloseHandle(handle);

            if !ok || size == 0 {
                return String::new();
            }
            let full = String::from_utf16_lossy(&buf[..size as usize]);
            Path::new(&full)
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or(&full)
                .to_string()
        }
    }

    fn read_window_title(hwnd: HWND) -> String {
        unsafe {
            let mut buf = [0u16; 512];
            let len = GetWindowTextW(hwnd, &mut buf);
            if len <= 0 {
                String::new()
            } else {
                String::from_utf16_lossy(&buf[..len as usize]).trim().to_string()
            }
        }
    }

    fn read_window_class(hwnd: HWND) -> String {
        unsafe {
            let mut buf = [0u16; 256];
            let len = GetClassNameW(hwnd, &mut buf);
            if len <= 0 {
                String::new()
            } else {
                String::from_utf16_lossy(&buf[..len as usize]).trim().to_string()
            }
        }
    }

    unsafe extern "system" fn enum_windows_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let state = &mut *(lparam.0 as *mut EnumState);

        if !IsWindowVisible(hwnd).as_bool() {
            return BOOL(1);
        }

        let ex_style = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
        if (ex_style & WS_EX_TOOLWINDOW.0) != 0 {
            if let Ok(owner) = GetWindow(hwnd, GW_OWNER) {
                if !owner.is_invalid() {
                    return BOOL(1);
                }
            }
        }

        let title = read_window_title(hwnd);
        if title.is_empty() {
            return BOOL(1);
        }

        let is_minimized = IsIconic(hwnd).as_bool();
        let is_maximized = IsZoomed(hwnd).as_bool();

        let mut raw_rect = RECT::default();
        if GetWindowRect(hwnd, &mut raw_rect).is_err() && !is_minimized {
            return BOOL(1);
        }

        let rect = ScreenRect {
            left: raw_rect.left,
            top: raw_rect.top,
            right: raw_rect.right,
            bottom: raw_rect.bottom,
        };

        // Keep minimized windows even though Win32 places them at (-32000, -32000)
        // so focus_or_open can restore existing Chrome/FL Studio/VS Code windows!
        if !is_minimized && (rect.width() <= 1 || rect.height() <= 1) {
            return BOOL(1);
        }

        let mut pid = 0u32;
        let _ = GetWindowThreadProcessId(hwnd, Some(&mut pid));
        let process_name = query_process_basename(pid);
        let class_name = read_window_class(hwnd);

        let (cx, cy) = rect.center_px();
        let (nx, ny) = if is_minimized {
            (500, 500)
        } else {
            px_to_norm(cx, cy, state.screen_w, state.screen_h)
        };

        state.windows.push(WindowInfo {
            hwnd: hwnd.0 as usize as u64,
            pid,
            process_name,
            title,
            class_name,
            is_foreground: hwnd == state.fg_hwnd,
            is_minimized,
            is_maximized,
            rect,
            norm_center: [nx, ny],
        });

        BOOL(1)
    }

    pub fn list_open_windows_win32() -> Vec<WindowInfo> {
        let (screen_w, screen_h, _) = primary_screen_metrics();
        unsafe {
            let fg_hwnd = GetForegroundWindow();
            let mut state = EnumState {
                fg_hwnd,
                screen_w,
                screen_h,
                windows: Vec::with_capacity(32),
            };
            let _ = EnumWindows(
                Some(enum_windows_proc),
                LPARAM(&mut state as *mut EnumState as isize),
            );
            state.windows.sort_by_key(|w| !w.is_foreground);
            state.windows
        }
    }

    struct ComGuard(bool);
    impl Drop for ComGuard {
        fn drop(&mut self) {
            if self.0 {
                unsafe {
                    CoUninitialize();
                }
            }
        }
    }

    fn control_type_info(ct: UIA_CONTROLTYPE_ID) -> (&'static str, bool) {
        match ct {
            UIA_ButtonControlTypeId => ("Button", true),
            UIA_EditControlTypeId => ("Edit", true),
            UIA_HyperlinkControlTypeId => ("Hyperlink", true),
            UIA_MenuItemControlTypeId => ("MenuItem", true),
            UIA_TabItemControlTypeId => ("TabItem", true),
            UIA_ListItemControlTypeId => ("ListItem", true),
            UIA_TreeItemControlTypeId => ("TreeItem", true),
            UIA_ComboBoxControlTypeId => ("ComboBox", true),
            UIA_CheckBoxControlTypeId => ("CheckBox", true),
            UIA_RadioButtonControlTypeId => ("RadioButton", true),
            UIA_SliderControlTypeId => ("Slider", true),
            UIA_SpinnerControlTypeId => ("Spinner", true),
            UIA_SplitButtonControlTypeId => ("SplitButton", true),
            UIA_DataItemControlTypeId => ("DataItem", true),
            UIA_DocumentControlTypeId => ("Document", true),
            UIA_MenuControlTypeId => ("Menu", true),
            UIA_MenuBarControlTypeId => ("MenuBar", true),
            UIA_ToolBarControlTypeId => ("ToolBar", true),
            UIA_TextControlTypeId => ("Text", false),
            UIA_CustomControlTypeId => ("Custom", false),
            _ => ("Control", false),
        }
    }

    pub fn inspect_foreground_uia_with_timeout(max_elements: usize) -> Vec<UiElement> {
        let (tx, rx) = mpsc::channel();
        let spawn_res = thread::Builder::new()
            .name("aether-uia-walk".to_string())
            .spawn(move || {
                let res = inspect_foreground_uia_mta(max_elements);
                let _ = tx.send(res);
            });

        if spawn_res.is_err() {
            return Vec::new();
        }

        match rx.recv_timeout(Duration::from_millis(1500)) {
            Ok(elements) => elements,
            Err(_) => {
                tracing::debug!("UIA foreground walk timed out at 1500ms; returning empty fallback");
                Vec::new()
            }
        }
    }

    fn inspect_foreground_uia_mta(max_elements: usize) -> Vec<UiElement> {
        let (screen_w, screen_h, _) = primary_screen_metrics();
        unsafe {
            let hr = CoInitializeEx(None, COINIT_MULTITHREADED);
            let _com_guard = ComGuard(hr == S_OK || hr == S_FALSE);

            let fg_hwnd = GetForegroundWindow();
            if fg_hwnd.is_invalid() {
                return Vec::new();
            }
            let window_title = read_window_title(fg_hwnd);

            let Ok(uia): Result<IUIAutomation, _> =
                CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER)
            else {
                return Vec::new();
            };

            let Ok(root) = uia.ElementFromHandle(fg_hwnd) else {
                return Vec::new();
            };
            let Ok(walker) = uia.ControlViewWalker() else {
                return Vec::new();
            };

            let deadline = Instant::now() + Duration::from_millis(1200);
            let max_depth = 12usize;
            let max_visited = 1200usize;

            let mut queue: VecDeque<(IUIAutomationElement, usize)> = VecDeque::with_capacity(128);
            queue.push_back((root, 0));

            let mut out: Vec<UiElement> = Vec::with_capacity(max_elements.min(128));
            let mut seen: HashSet<(String, u16, u16)> = HashSet::new();
            let mut visited = 0usize;

            while let Some((el, depth)) = queue.pop_front() {
                if out.len() >= max_elements || visited >= max_visited || Instant::now() >= deadline
                {
                    break;
                }
                visited += 1;

                if depth > 0 {
                    if let (Ok(ct), Ok(rect_raw)) =
                        (el.CurrentControlType(), el.CurrentBoundingRectangle())
                    {
                        let (ct_name, is_interactive) = control_type_info(ct);
                        let rect = ScreenRect {
                            left: rect_raw.left,
                            top: rect_raw.top,
                            right: rect_raw.right,
                            bottom: rect_raw.bottom,
                        };
                        let visible_bounds = rect.width() >= 4
                            && rect.height() >= 4
                            && rect.right > 0
                            && rect.bottom > 0
                            && rect.left < screen_w as i32
                            && rect.top < screen_h as i32;

                        if visible_bounds {
                            let name = el
                                .CurrentName()
                                .map(|b| b.to_string().trim().to_string())
                                .unwrap_or_default();
                            let automation_id = el
                                .CurrentAutomationId()
                                .map(|b| b.to_string().trim().to_string())
                                .unwrap_or_default();

                            let keep = if is_interactive {
                                !name.is_empty() || !automation_id.is_empty() || ct == UIA_EditControlTypeId
                            } else {
                                // Keep named Text/Custom controls only when concise & actionable
                                !name.is_empty() && name.len() <= 64 && ct == UIA_CustomControlTypeId
                            };

                            if keep {
                                let (cx, cy) = rect.center_px();
                                let (norm_x, norm_y) = px_to_norm(cx, cy, screen_w, screen_h);
                                let display_name = if !name.is_empty() {
                                    name.chars().take(80).collect::<String>()
                                } else if !automation_id.is_empty() {
                                    automation_id.chars().take(60).collect::<String>()
                                } else {
                                    ct_name.to_string()
                                };

                                if seen.insert((display_name.clone(), norm_x, norm_y)) {
                                    let is_enabled = el
                                        .CurrentIsEnabled()
                                        .map(|b| b.as_bool())
                                        .unwrap_or(true);
                                    let is_focused = el
                                        .CurrentHasKeyboardFocus()
                                        .map(|b| b.as_bool())
                                        .unwrap_or(false);

                                    let value = if matches!(
                                        ct,
                                        UIA_EditControlTypeId
                                            | UIA_ComboBoxControlTypeId
                                            | UIA_DocumentControlTypeId
                                    ) {
                                        el.GetCurrentPattern(UIA_ValuePatternId)
                                            .ok()
                                            .and_then(|unk| {
                                                unk.cast::<IUIAutomationValuePattern>().ok()
                                            })
                                            .and_then(|vp| vp.CurrentValue().ok())
                                            .map(|b| b.to_string().chars().take(96).collect::<String>())
                                            .filter(|s| !s.is_empty())
                                    } else {
                                        None
                                    };

                                    out.push(UiElement {
                                        id: out.len(),
                                        name: display_name,
                                        control_type: ct_name.to_string(),
                                        automation_id,
                                        value,
                                        norm_x,
                                        norm_y,
                                        rect,
                                        is_enabled,
                                        is_focused,
                                        window_title: window_title.clone(),
                                    });
                                }
                            }
                        }
                    }
                }

                if depth < max_depth {
                    if let Ok(mut child) = walker.GetFirstChildElement(&el) {
                        let mut sibling_count = 0usize;
                        loop {
                            queue.push_back((child.clone(), depth + 1));
                            sibling_count += 1;
                            if sibling_count >= 96 || Instant::now() >= deadline {
                                break;
                            }
                            match walker.GetNextSiblingElement(&child) {
                                Ok(next) => child = next,
                                Err(_) => break,
                            }
                        }
                    }
                }
            }

            out
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn desktop_observer_collects_windows_uia_jpeg_and_reconciles_memory() {
        let observer = DesktopObserver::new();
        let memory = SessionMemory::new();
        let req = ObserveRequest {
            include_screenshot: true,
            include_uia: true,
            include_windows: true,
            max_width: Some(640),
            jpeg_quality: Some(72),
            max_uia_elements: Some(20),
            foreground_only_uia: false,
        };

        let res = observer
            .observe(&req, &memory, None)
            .expect("observe should succeed");
        assert!(res.screen_width > 0 && res.screen_height > 0);
        assert!(res.screenshot_jpeg_base64.is_some());
        #[cfg(not(windows))]
        {
            assert!(!res.open_windows.is_empty());
            assert!(res.foreground_window.is_some());
            assert!(!res.uia_elements.is_empty());
            assert!(!res.uia_compact_table.is_empty());
            // SessionMemory should now track the discovered apps (e.g. chrome, fl64 on mock)
            assert!(!res.session_memory.opened_apps.is_empty());
        }
        #[cfg(windows)]
        {
            if !res.open_windows.is_empty() {
                assert!(!res.session_memory.opened_apps.is_empty());
            }
        }
    }
}
