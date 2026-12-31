//! Windows top-level window enumeration (`EnumWindows`), single-roundtrip cached COM UI Automation
//! (`CUIAutomation8` / `IUIAutomation2` + `ElementFromHandleBuildCache`), fail-closed `IsPassword`
//! guard, zero-mouse-steal background actuation, and `DesktopObserver` for Aether v4.0.
//!
//! Compiles cleanly on both Windows (`#[cfg(windows)]` with `windows = 0.58`) and
//! Linux/macOS (`#[cfg(not(windows))]`) with deterministic mock desktop state for tests.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine;
use chrono::Utc;

use crate::memory::SessionMemory;
use crate::platform::capture::{
    capture_screen_jpeg, primary_screen_metrics, DEFAULT_JPEG_QUALITY, DEFAULT_MAX_WIDTH,
};
use crate::protocol::{
    format_uia_compact_table, FlStatus, ObserveRequest, ObserveResult, ScreenRect, UiElement,
    WindowInfo,
};

/// Default maximum number of UI Automation controls returned per observation.
pub const DEFAULT_MAX_UIA_ELEMENTS: usize = 120;

/// COM UIA connection/transaction timeout (ms) applied via `IUIAutomation2`.
pub const UIA_TIMEOUT_MS: u32 = 2000;

/// Maximum normalized-grid hit-test radius used by `try_uia_invoke_at_norm`.
const UIA_HIT_TEST_RADIUS_NORM: i32 = 28;

/// Cached target descriptor enabling zero-mouse-steal background UIA actuation.
#[derive(Debug, Clone)]
pub struct ElementActionTarget {
    pub id: usize,
    pub hwnd: u64,
    pub name: String,
    pub control_type: String,
    pub rect: ScreenRect,
    pub norm_x: u16,
    pub norm_y: u16,
    pub is_enabled: bool,
    pub is_password: bool,
    #[cfg(windows)]
    pub runtime_id: Vec<i32>,
}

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
/// Runs inside MTA COM with `IUIAutomation2` `2000ms` timeouts and single-roundtrip
/// `ElementFromHandleBuildCache` so hung or deep Electron/Chrome trees never stall Aether.
pub fn inspect_foreground_uia(max_elements: usize) -> Vec<UiElement> {
    let limit = max_elements.clamp(1, 500);

    #[cfg(windows)]
    {
        let (elements, _targets) = win_uia::inspect_foreground_uia_with_timeout(limit);
        elements
    }

    #[cfg(not(windows))]
    {
        mock_uia::mock_uia_elements(limit)
    }
}

/// Zero-token cached UIA + top-level window enumerator + fast JPEG screen capture observer
/// with zero-mouse-steal background `Invoke`/`SetValue` actuation.
#[derive(Clone, Default)]
pub struct DesktopObserver {
    cached_targets: Arc<Mutex<HashMap<usize, ElementActionTarget>>>,
}

impl DesktopObserver {
    /// Construct a new `DesktopObserver`.
    pub fn new() -> Self {
        Self {
            cached_targets: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Enumerate live visible top-level windows.
    pub fn enumerate_windows(&self) -> Vec<WindowInfo> {
        list_open_windows()
    }

    /// Inspect interactive UIA controls of the foreground window and refresh the cached target map.
    pub fn inspect_uia(&self, max_elements: usize) -> Vec<UiElement> {
        let limit = max_elements.clamp(1, 500);

        #[cfg(windows)]
        let (elements, targets) = win_uia::inspect_foreground_uia_with_timeout(limit);

        #[cfg(not(windows))]
        let (elements, targets) = {
            let els = mock_uia::mock_uia_elements(limit);
            let fg_hwnd = mock_uia::list_mock_windows()
                .into_iter()
                .find(|w| w.is_foreground)
                .map(|w| w.hwnd)
                .unwrap_or(0);
            let tgs = els
                .iter()
                .map(|el| ElementActionTarget {
                    id: el.id,
                    hwnd: fg_hwnd,
                    name: el.name.clone(),
                    control_type: el.control_type.clone(),
                    rect: el.rect,
                    norm_x: el.norm_x,
                    norm_y: el.norm_y,
                    is_enabled: el.is_enabled,
                    is_password: mock_uia::is_mock_password_name(&el.name),
                })
                .collect::<Vec<_>>();
            (els, tgs)
        };

        self.store_targets(targets);
        elements
    }

    fn store_targets(&self, targets: Vec<ElementActionTarget>) {
        let mut guard = self.cached_targets.lock().unwrap_or_else(|e| e.into_inner());
        guard.clear();
        for t in targets {
            guard.insert(t.id, t);
        }
    }

    fn get_target(&self, element_id: usize) -> Option<ElementActionTarget> {
        let guard = self.cached_targets.lock().unwrap_or_else(|e| e.into_inner());
        guard.get(&element_id).cloned()
    }

    /// Test/diagnostic helper to seed cached action targets (e.g., verifying `IsPassword` fail-closed).
    #[cfg(test)]
    pub(crate) fn seed_cached_target(&self, target: ElementActionTarget) {
        let mut guard = self.cached_targets.lock().unwrap_or_else(|e| e.into_inner());
        guard.insert(target.id, target);
    }

    /// Attempt zero-mouse-steal background UIA invocation (`InvokePattern`, `TogglePattern`,
    /// `SelectionItemPattern`, `ExpandCollapsePattern`, or `PostMessageW(BM_CLICK)` fallback)
    /// for a previously observed `element_id`.
    ///
    /// Returns `Ok(true)` if invoked directly without moving the OS mouse, `Ok(false)` if
    /// unavailable/uncached, or `Err` on fail-closed security rejection (e.g. password field).
    pub fn try_uia_invoke(&self, element_id: usize) -> Result<bool, String> {
        let Some(target) = self.get_target(element_id) else {
            return Ok(false);
        };
        if !target.is_enabled {
            return Ok(false);
        }
        if target.is_password {
            return Err("Refused to auto-invoke password field (IsPassword=true)".to_string());
        }

        #[cfg(windows)]
        {
            win_uia::try_invoke_target(&target)
        }

        #[cfg(not(windows))]
        {
            let actionable = matches!(
                target.control_type.as_str(),
                "Button"
                    | "Hyperlink"
                    | "MenuItem"
                    | "TabItem"
                    | "CheckBox"
                    | "RadioButton"
                    | "SplitButton"
                    | "ListItem"
                    | "TreeItem"
                    | "Custom"
            );
            Ok(actionable)
        }
    }

    /// Attempt zero-mouse-steal background UIA `ValuePattern::SetValue` for a previously
    /// observed `element_id`.
    ///
    /// Fail-closed: refuses to auto-type into any control where `IsPassword == true`.
    pub fn try_uia_set_value(&self, element_id: usize, text: &str) -> Result<bool, String> {
        let Some(target) = self.get_target(element_id) else {
            return Ok(false);
        };
        if !target.is_enabled {
            return Ok(false);
        }
        if target.is_password {
            return Err(
                "Refused to set value on password field (IsPassword=true fail-closed guard)"
                    .to_string(),
            );
        }

        #[cfg(windows)]
        {
            win_uia::try_set_value_target(&target, text)
        }

        #[cfg(not(windows))]
        {
            let editable = matches!(
                target.control_type.as_str(),
                "Edit" | "ComboBox" | "Document"
            );
            if editable {
                mock_uia::record_mock_set_value(element_id, text);
                Ok(true)
            } else {
                Ok(false)
            }
        }
    }

    /// Hit-test the cached non-password actionable UIA controls near `(norm_x, norm_y)`
    /// and invoke the closest match directly without stealing the OS mouse cursor.
    ///
    /// Ideal for zero-contention parallel actuation in `Burst` mode.
    pub fn try_uia_invoke_at_norm(&self, norm_x: u16, norm_y: u16) -> Result<bool, String> {
        let candidate_id = {
            let guard = self.cached_targets.lock().unwrap_or_else(|e| e.into_inner());
            let nx = norm_x as i32;
            let ny = norm_y as i32;
            let radius_sq = UIA_HIT_TEST_RADIUS_NORM * UIA_HIT_TEST_RADIUS_NORM;
            guard
                .values()
                .filter(|t| t.is_enabled && !t.is_password)
                .filter_map(|t| {
                    let dx = t.norm_x as i32 - nx;
                    let dy = t.norm_y as i32 - ny;
                    let dist_sq = dx * dx + dy * dy;
                    if dist_sq <= radius_sq {
                        Some((dist_sq, t.id))
                    } else {
                        None
                    }
                })
                .min_by_key(|(d, _)| *d)
                .map(|(_, id)| id)
        };

        match candidate_id {
            Some(id) => self.try_uia_invoke(id),
            None => Ok(false),
        }
    }

    /// Run a full perception pass (`aether_observe`):
    /// captures screenshot JPEG (optional), enumerates live windows, reconciles `SessionMemory`,
    /// extracts foreground UIA controls (optional, refreshing cached targets), and packages an
    /// `ObserveResult`.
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
            self.inspect_uia(max_el)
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

    pub fn is_mock_password_name(name: &str) -> bool {
        let lower = name.to_ascii_lowercase();
        lower.contains("password") || lower.contains("passcode")
    }

    fn mock_set_value_log() -> &'static Mutex<Vec<(usize, String)>> {
        static LOG: OnceLock<Mutex<Vec<(usize, String)>>> = OnceLock::new();
        LOG.get_or_init(|| Mutex::new(Vec::new()))
    }

    pub fn record_mock_set_value(id: usize, text: &str) {
        let mut guard = mock_set_value_log().lock().unwrap_or_else(|e| e.into_inner());
        guard.push((id, text.to_string()));
    }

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
    use std::ffi::c_void;
    use std::path::Path;
    use std::sync::mpsc;
    use std::thread;
    use std::time::{Duration, Instant};

    use windows::core::{Interface, BSTR, PWSTR};
    use windows::Win32::Foundation::{CloseHandle, BOOL, HWND, LPARAM, RECT, S_FALSE, S_OK, WPARAM};
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
    };
    use windows::Win32::System::Ole::SafeArrayGetElement;
    use windows::Win32::System::Threading::{
        OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
        PROCESS_QUERY_LIMITED_INFORMATION,
    };
    use windows::Win32::UI::Accessibility::{
        CUIAutomation, CUIAutomation8, ExpandCollapseState_Expanded, IUIAutomation,
        IUIAutomation2, IUIAutomationCacheRequest, IUIAutomationElement,
        IUIAutomationExpandCollapsePattern, IUIAutomationInvokePattern,
        IUIAutomationSelectionItemPattern, IUIAutomationTogglePattern, IUIAutomationValuePattern,
        TreeScope_Subtree, UIA_AutomationIdPropertyId, UIA_BoundingRectanglePropertyId,
        UIA_ButtonControlTypeId, UIA_CheckBoxControlTypeId, UIA_ComboBoxControlTypeId,
        UIA_ControlTypePropertyId, UIA_CONTROLTYPE_ID, UIA_CustomControlTypeId,
        UIA_DataItemControlTypeId, UIA_DocumentControlTypeId, UIA_EditControlTypeId,
        UIA_ExpandCollapsePatternId, UIA_HasKeyboardFocusPropertyId, UIA_HyperlinkControlTypeId,
        UIA_InvokePatternId, UIA_IsEnabledPropertyId, UIA_IsOffscreenPropertyId,
        UIA_IsPasswordPropertyId, UIA_ListItemControlTypeId, UIA_MenuBarControlTypeId,
        UIA_MenuControlTypeId, UIA_MenuItemControlTypeId, UIA_NamePropertyId,
        UIA_RadioButtonControlTypeId, UIA_SelectionItemPatternId, UIA_SliderControlTypeId,
        UIA_SpinnerControlTypeId, UIA_SplitButtonControlTypeId, UIA_TabItemControlTypeId,
        UIA_TextControlTypeId, UIA_TogglePatternId, UIA_ToolBarControlTypeId,
        UIA_TreeItemControlTypeId, UIA_ValuePatternId,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetClassNameW, GetForegroundWindow, GetWindow, GetWindowLongW, GetWindowRect,
        GetWindowTextW, GetWindowThreadProcessId, IsIconic, IsWindow, IsWindowVisible, IsZoomed,
        PostMessageW, GWL_EXSTYLE, GW_OWNER, WS_EX_TOOLWINDOW,
    };

    use super::{ElementActionTarget, UIA_TIMEOUT_MS};
    use crate::platform::capture::primary_screen_metrics;
    use crate::protocol::{px_to_norm, ScreenRect, UiElement, WindowInfo};

    const BM_CLICK: u32 = 0x00F5;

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

    /// Create `IUIAutomation` preferring `CUIAutomation8` (`IUIAutomation2`) with
    /// `2000ms` connection and transaction timeouts, falling back to `CUIAutomation`.
    unsafe fn create_uia() -> Option<IUIAutomation> {
        if let Ok(uia8) =
            CoCreateInstance::<_, IUIAutomation>(&CUIAutomation8, None, CLSCTX_INPROC_SERVER)
        {
            if let Ok(uia2) = uia8.cast::<IUIAutomation2>() {
                let _ = uia2.SetConnectionTimeout(UIA_TIMEOUT_MS);
                let _ = uia2.SetTransactionTimeout(UIA_TIMEOUT_MS);
            }
            return Some(uia8);
        }
        CoCreateInstance::<_, IUIAutomation>(&CUIAutomation, None, CLSCTX_INPROC_SERVER).ok()
    }

    /// Build a single-roundtrip `IUIAutomationCacheRequest` caching all required properties
    /// across `TreeScope_Subtree` using `ControlViewCondition`.
    unsafe fn build_cache_request(uia: &IUIAutomation) -> Option<IUIAutomationCacheRequest> {
        let req = uia.CreateCacheRequest().ok()?;
        let _ = req.AddProperty(UIA_NamePropertyId);
        let _ = req.AddProperty(UIA_ControlTypePropertyId);
        let _ = req.AddProperty(UIA_AutomationIdPropertyId);
        let _ = req.AddProperty(UIA_BoundingRectanglePropertyId);
        let _ = req.AddProperty(UIA_IsEnabledPropertyId);
        let _ = req.AddProperty(UIA_HasKeyboardFocusPropertyId);
        let _ = req.AddProperty(UIA_IsOffscreenPropertyId);
        let _ = req.AddProperty(UIA_IsPasswordPropertyId);
        let _ = req.SetTreeScope(TreeScope_Subtree);
        if let Ok(cond) = uia.ControlViewCondition() {
            let _ = req.SetTreeFilter(&cond);
        }
        Some(req)
    }

    /// Extract a UIA `RuntimeId` `SAFEARRAY` of `i32` into a `Vec<i32>`.
    unsafe fn read_runtime_id(el: &IUIAutomationElement) -> Vec<i32> {
        let Ok(psa) = el.GetRuntimeId() else {
            return Vec::new();
        };
        if psa.is_null() {
            return Vec::new();
        }
        let lbound = (*psa).rgsabound[0].lLbound;
        let count = (*psa).rgsabound[0].cElements as i32;
        let mut out = Vec::with_capacity(count.max(0) as usize);
        for i in 0..count {
            let idx = lbound + i;
            let mut val: i32 = 0;
            if SafeArrayGetElement(psa, &idx, &mut val as *mut i32 as *mut c_void).is_ok() {
                out.push(val);
            }
        }
        out
    }

    #[allow(non_upper_case_globals)]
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

    pub fn inspect_foreground_uia_with_timeout(
        max_elements: usize,
    ) -> (Vec<UiElement>, Vec<ElementActionTarget>) {
        let (tx, rx) = mpsc::channel();
        let spawn_res = thread::Builder::new()
            .name("aether-uia-walk".to_string())
            .spawn(move || {
                let res = inspect_foreground_uia_mta(max_elements);
                let _ = tx.send(res);
            });

        if spawn_res.is_err() {
            return (Vec::new(), Vec::new());
        }

        match rx.recv_timeout(Duration::from_millis(UIA_TIMEOUT_MS as u64 + 250)) {
            Ok(pair) => pair,
            Err(_) => {
                tracing::debug!(
                    "UIA foreground cached walk timed out at {}ms; returning empty fallback",
                    UIA_TIMEOUT_MS + 250
                );
                (Vec::new(), Vec::new())
            }
        }
    }

    fn inspect_foreground_uia_mta(max_elements: usize) -> (Vec<UiElement>, Vec<ElementActionTarget>) {
        let (screen_w, screen_h, _) = primary_screen_metrics();
        unsafe {
            let hr = CoInitializeEx(None, COINIT_MULTITHREADED);
            let _com_guard = ComGuard(hr == S_OK || hr == S_FALSE);

            let fg_hwnd = GetForegroundWindow();
            if fg_hwnd.is_invalid() {
                return (Vec::new(), Vec::new());
            }
            let hwnd_u64 = fg_hwnd.0 as usize as u64;
            let window_title = read_window_title(fg_hwnd);

            let Some(uia) = create_uia() else {
                return (Vec::new(), Vec::new());
            };
            let Some(cache_req) = build_cache_request(&uia) else {
                return (Vec::new(), Vec::new());
            };

            // Single cross-process COM roundtrip fetching the entire filtered subtree & properties.
            let Ok(root) = uia.ElementFromHandleBuildCache(fg_hwnd, &cache_req) else {
                return (Vec::new(), Vec::new());
            };

            let deadline = Instant::now() + Duration::from_millis(1600);
            let max_depth = 14usize;
            let max_visited = 1600usize;

            let mut queue: VecDeque<(IUIAutomationElement, usize)> = VecDeque::with_capacity(128);
            queue.push_back((root, 0));

            let mut out: Vec<UiElement> = Vec::with_capacity(max_elements.min(128));
            let mut targets: Vec<ElementActionTarget> = Vec::with_capacity(max_elements.min(128));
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
                        (el.CachedControlType(), el.CachedBoundingRectangle())
                    {
                        let is_offscreen = el.CachedIsOffscreen().map(|b| b.as_bool()).unwrap_or(false);
                        let (ct_name, is_interactive) = control_type_info(ct);
                        let rect = ScreenRect {
                            left: rect_raw.left,
                            top: rect_raw.top,
                            right: rect_raw.right,
                            bottom: rect_raw.bottom,
                        };
                        let visible_bounds = !is_offscreen
                            && rect.width() >= 4
                            && rect.height() >= 4
                            && rect.right > 0
                            && rect.bottom > 0
                            && rect.left < screen_w as i32
                            && rect.top < screen_h as i32;

                        if visible_bounds {
                            let name = el
                                .CachedName()
                                .map(|b| b.to_string().trim().to_string())
                                .unwrap_or_default();
                            let automation_id = el
                                .CachedAutomationId()
                                .map(|b| b.to_string().trim().to_string())
                                .unwrap_or_default();

                            let keep = if is_interactive {
                                !name.is_empty()
                                    || !automation_id.is_empty()
                                    || ct == UIA_EditControlTypeId
                            } else {
                                !name.is_empty()
                                    && name.len() <= 64
                                    && ct == UIA_CustomControlTypeId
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
                                    let is_enabled =
                                        el.CachedIsEnabled().map(|b| b.as_bool()).unwrap_or(true);
                                    let is_focused = el
                                        .CachedHasKeyboardFocus()
                                        .map(|b| b.as_bool())
                                        .unwrap_or(false);
                                    // Fail-closed: treat any error reading IsPassword as unknown/false,
                                    // and strictly block ValuePattern readback when IsPassword is true.
                                    let is_password =
                                        el.CachedIsPassword().map(|b| b.as_bool()).unwrap_or(false);

                                    #[allow(non_upper_case_globals)]
                                    let value = if !is_password
                                        && matches!(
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
                                            .map(|b| {
                                                b.to_string().chars().take(96).collect::<String>()
                                            })
                                            .filter(|s| !s.is_empty())
                                    } else {
                                        None
                                    };

                                    let id = out.len();
                                    let runtime_id = read_runtime_id(&el);

                                    out.push(UiElement {
                                        id,
                                        name: display_name.clone(),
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

                                    targets.push(ElementActionTarget {
                                        id,
                                        hwnd: hwnd_u64,
                                        name: display_name,
                                        control_type: ct_name.to_string(),
                                        rect,
                                        norm_x,
                                        norm_y,
                                        is_enabled,
                                        is_password,
                                        runtime_id,
                                    });
                                }
                            }
                        }
                    }
                }

                if depth < max_depth {
                    if let Ok(children) = el.GetCachedChildren() {
                        if let Ok(len) = children.Length() {
                            for i in 0..len.min(96) {
                                if Instant::now() >= deadline {
                                    break;
                                }
                                if let Ok(child) = children.GetElement(i) {
                                    queue.push_back((child, depth + 1));
                                }
                            }
                        }
                    }
                }
            }

            (out, targets)
        }
    }

    unsafe fn find_live_element(
        uia: &IUIAutomation,
        target: &ElementActionTarget,
    ) -> Option<IUIAutomationElement> {
        let (cx, cy) = target.rect.center_px();
        let pt = windows::Win32::Foundation::POINT {
            x: cx.round() as i32,
            y: cy.round() as i32,
        };
        if let Ok(el) = uia.ElementFromPoint(pt) {
            if !target.runtime_id.is_empty() {
                let rid = read_runtime_id(&el);
                if rid == target.runtime_id {
                    return Some(el);
                }
            } else {
                return Some(el);
            }
        }

        // Fallback: inspect cached foreground HWND if point hit-test was obscured.
        let hwnd = HWND(target.hwnd as usize as *mut c_void);
        if !hwnd.is_invalid() && IsWindow(hwnd).as_bool() {
            if let Ok(el) = uia.ElementFromHandle(hwnd) {
                return Some(el);
            }
        }
        None
    }

    pub fn try_invoke_target(target: &ElementActionTarget) -> Result<bool, String> {
        unsafe {
            let hr = CoInitializeEx(None, COINIT_MULTITHREADED);
            let _com_guard = ComGuard(hr == S_OK || hr == S_FALSE);

            if let Some(uia) = create_uia() {
                if let Some(el) = find_live_element(&uia, target) {
                    if el.CurrentIsPassword().map(|b| b.as_bool()).unwrap_or(false) {
                        return Err(
                            "Refused to invoke password field (IsPassword=true fail-closed guard)"
                                .to_string(),
                        );
                    }

                    // 1. InvokePattern
                    if let Ok(unk) = el.GetCurrentPattern(UIA_InvokePatternId) {
                        if let Ok(pat) = unk.cast::<IUIAutomationInvokePattern>() {
                            if pat.Invoke().is_ok() {
                                return Ok(true);
                            }
                        }
                    }

                    // 2. TogglePattern
                    if let Ok(unk) = el.GetCurrentPattern(UIA_TogglePatternId) {
                        if let Ok(pat) = unk.cast::<IUIAutomationTogglePattern>() {
                            if pat.Toggle().is_ok() {
                                return Ok(true);
                            }
                        }
                    }

                    // 3. SelectionItemPattern
                    if let Ok(unk) = el.GetCurrentPattern(UIA_SelectionItemPatternId) {
                        if let Ok(pat) = unk.cast::<IUIAutomationSelectionItemPattern>() {
                            if pat.Select().is_ok() {
                                return Ok(true);
                            }
                        }
                    }

                    // 4. ExpandCollapsePattern
                    if let Ok(unk) = el.GetCurrentPattern(UIA_ExpandCollapsePatternId) {
                        if let Ok(pat) = unk.cast::<IUIAutomationExpandCollapsePattern>() {
                            let state = pat.CurrentExpandCollapseState();
                            #[allow(non_upper_case_globals)]
                            let res = if matches!(state, Ok(ExpandCollapseState_Expanded)) {
                                pat.Collapse()
                            } else {
                                pat.Expand()
                            };
                            if res.is_ok() {
                                return Ok(true);
                            }
                        }
                    }
                }
            }

            // 5. Fallback: PostMessageW(BM_CLICK) for classic Win32 button HWNDs.
            let hwnd = HWND(target.hwnd as usize as *mut c_void);
            if !hwnd.is_invalid() && IsWindow(hwnd).as_bool() && target.control_type == "Button" {
                let _ = PostMessageW(hwnd, BM_CLICK, WPARAM(0), LPARAM(0));
                return Ok(true);
            }

            Ok(false)
        }
    }

    pub fn try_set_value_target(target: &ElementActionTarget, text: &str) -> Result<bool, String> {
        unsafe {
            let hr = CoInitializeEx(None, COINIT_MULTITHREADED);
            let _com_guard = ComGuard(hr == S_OK || hr == S_FALSE);

            let Some(uia) = create_uia() else {
                return Ok(false);
            };
            let Some(el) = find_live_element(&uia, target) else {
                return Ok(false);
            };

            if el.CurrentIsPassword().map(|b| b.as_bool()).unwrap_or(false) {
                return Err(
                    "Refused to set value on password field (IsPassword=true fail-closed guard)"
                        .to_string(),
                );
            }

            if let Ok(unk) = el.GetCurrentPattern(UIA_ValuePatternId) {
                if let Ok(vp) = unk.cast::<IUIAutomationValuePattern>() {
                    if vp.SetValue(&BSTR::from(text)).is_ok() {
                        return Ok(true);
                    }
                }
            }
            Ok(false)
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
            assert!(!res.session_memory.opened_apps.is_empty());

            // Cached zero-mouse-steal actuation works on mock controls.
            assert!(observer.try_uia_invoke(1).unwrap()); // New Tab button
            assert!(observer.try_uia_set_value(0, "https://github.com").unwrap()); // Address bar
            assert!(observer.try_uia_invoke_at_norm(220, 18).unwrap()); // Hit-test New Tab
            assert!(!observer.try_uia_invoke_at_norm(900, 900).unwrap()); // Empty region
        }
        #[cfg(windows)]
        {
            if !res.open_windows.is_empty() {
                assert!(!res.session_memory.opened_apps.is_empty());
            }
        }
    }

    #[test]
    fn uia_is_password_guard_fails_closed() {
        let observer = DesktopObserver::new();
        observer.seed_cached_target(ElementActionTarget {
            id: 99,
            hwnd: 0x1001,
            name: "Password".to_string(),
            control_type: "Edit".to_string(),
            rect: ScreenRect {
                left: 100,
                top: 100,
                right: 300,
                bottom: 132,
            },
            norm_x: 104,
            norm_y: 107,
            is_enabled: true,
            is_password: true,
            #[cfg(windows)]
            runtime_id: Vec::new(),
        });

        let invoke_err = observer.try_uia_invoke(99).unwrap_err();
        assert!(invoke_err.contains("IsPassword"));

        let set_err = observer.try_uia_set_value(99, "s3cr3t").unwrap_err();
        assert!(set_err.contains("IsPassword"));

        // Hit-test skips password fields safely without erroring.
        assert!(!observer.try_uia_invoke_at_norm(104, 107).unwrap());
    }
}
