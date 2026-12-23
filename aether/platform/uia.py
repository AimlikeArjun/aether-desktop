"""Windows 11 UI Automation (UIA) fast single-IPC inspector on a dedicated COM-MTA thread.

Extracts the active foreground window title, process executable name, and a
batched tree of interactive UI controls normalized to Aether's ``0..999`` grid
using ``comtypes`` + ``CUIAutomation8`` + ``IUIAutomationCacheRequest``.

Also detects password fields (``UIA_IsPasswordPropertyId``) so ``ScreenCapturer``
can redact sensitive input boxes locally before encoding frames.

On Linux/macOS (or when ``comtypes`` is unavailable), degrades cleanly to a
realistic, deterministic mock backend so unit tests and CI pass everywhere.
"""

from __future__ import annotations

import concurrent.futures
import ctypes
import logging
import os
import queue
import sys
import threading
from typing import Any, Callable

from aether.models import UIElementInfo
from aether.platform.dpi import get_virtual_screen_rect

logger = logging.getLogger(__name__)

# UIA Property IDs (UIAutomationClient.h)
UIA_BoundingRectanglePropertyId: int = 30001
UIA_ControlTypePropertyId: int = 30003
UIA_NamePropertyId: int = 30005
UIA_IsEnabledPropertyId: int = 30010
UIA_AutomationIdPropertyId: int = 30011
UIA_IsPasswordPropertyId: int = 30019
UIA_IsOffscreenPropertyId: int = 30022
UIA_ValueValuePropertyId: int = 30045

# UIA Pattern IDs
UIA_InvokePatternId: int = 10000
UIA_SelectionItemPatternId: int = 10010
UIA_TogglePatternId: int = 10015

# Interactive UIA ControlType IDs -> human-readable labels
INTERACTIVE_CONTROL_TYPES: dict[int, str] = {
    50000: "Button",
    50002: "CheckBox",
    50003: "ComboBox",
    50004: "Edit",
    50005: "Hyperlink",
    50007: "ListItem",
    50011: "MenuItem",
    50013: "RadioButton",
    50015: "Slider",
    50019: "TabItem",
    50021: "ToolBar",
    50024: "TreeItem",
    50030: "Document",
    50031: "SplitButton",
}

PROCESS_QUERY_LIMITED_INFORMATION: int = 0x1000
COINIT_MULTITHREADED: int = 0x0


_uia_user32: Any = None
_uia_kernel32: Any = None


def _get_uia_win32_libs() -> tuple[Any, Any]:
    global _uia_user32, _uia_kernel32
    if _uia_user32 is None or _uia_kernel32 is None:
        user32 = ctypes.WinDLL("user32", use_last_error=True)
        kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)

        user32.GetForegroundWindow.argtypes = []
        user32.GetForegroundWindow.restype = ctypes.c_void_p
        user32.GetWindowTextLengthW.argtypes = [ctypes.c_void_p]
        user32.GetWindowTextLengthW.restype = ctypes.c_int
        user32.GetWindowTextW.argtypes = [ctypes.c_void_p, ctypes.c_wchar_p, ctypes.c_int]
        user32.GetWindowTextW.restype = ctypes.c_int
        user32.GetWindowThreadProcessId.argtypes = [
            ctypes.c_void_p,
            ctypes.POINTER(ctypes.c_uint32),
        ]
        user32.GetWindowThreadProcessId.restype = ctypes.c_uint32

        kernel32.OpenProcess.argtypes = [ctypes.c_uint32, ctypes.c_int, ctypes.c_uint32]
        kernel32.OpenProcess.restype = ctypes.c_void_p
        kernel32.QueryFullProcessImageNameW.argtypes = [
            ctypes.c_void_p,
            ctypes.c_uint32,
            ctypes.c_wchar_p,
            ctypes.POINTER(ctypes.c_uint32),
        ]
        kernel32.QueryFullProcessImageNameW.restype = ctypes.c_int
        kernel32.CloseHandle.argtypes = [ctypes.c_void_p]
        kernel32.CloseHandle.restype = ctypes.c_int

        _uia_user32 = user32
        _uia_kernel32 = kernel32
    return _uia_user32, _uia_kernel32


def _get_foreground_window_win32() -> tuple[int, str, str]:
    """Return ``(hwnd, window_title, process_name)`` on Windows via cached pure ctypes."""
    if sys.platform != "win32":
        return 0, "", ""

    try:
        user32, kernel32 = _get_uia_win32_libs()

        hwnd = user32.GetForegroundWindow()
        if not hwnd:
            return 0, "", ""

        length = int(user32.GetWindowTextLengthW(hwnd))
        title = ""
        if length > 0:
            buf = ctypes.create_unicode_buffer(length + 1)
            user32.GetWindowTextW(hwnd, buf, length + 1)
            title = buf.value.strip()

        pid = ctypes.c_uint32(0)
        user32.GetWindowThreadProcessId(hwnd, ctypes.byref(pid))
        process_name = ""
        if pid.value:
            handle = kernel32.OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid.value)
            if handle:
                try:
                    size = ctypes.c_uint32(1024)
                    path_buf = ctypes.create_unicode_buffer(size.value)
                    if kernel32.QueryFullProcessImageNameW(
                        handle, 0, path_buf, ctypes.byref(size)
                    ):
                        process_name = os.path.basename(path_buf.value)
                finally:
                    kernel32.CloseHandle(handle)

        return int(hwnd), title, process_name
    except Exception as exc:
        logger.debug("Foreground window lookup failed: %s", exc)
        return 0, "", ""


def _norm_center(
    left: int,
    top: int,
    right: int,
    bottom: int,
    monitor_rect: tuple[int, int, int, int],
) -> tuple[int, int]:
    """Normalize the center of ``(left, top, right, bottom)`` into ``0..999``."""
    mon_l, mon_t, mon_w, mon_h = monitor_rect
    cx = (left + right) * 0.5
    cy = (top + bottom) * 0.5
    nx = int(round(((cx - mon_l) / max(mon_w - 1, 1)) * 999.0))
    ny = int(round(((cy - mon_t) / max(mon_h - 1, 1)) * 999.0))
    return max(0, min(999, nx)), max(0, min(999, ny))


def _default_mock_elements(monitor_rect: tuple[int, int, int, int]) -> list[UIElementInfo]:
    """Return realistic Windows 11 desktop mock elements for non-Windows/CI runs."""
    mon_l, mon_t, mon_w, mon_h = monitor_rect
    specs: list[tuple[str, str, str, tuple[float, float, float, float]]] = [
        ("Start", "Button", "StartButton", (0.42, 0.955, 0.45, 0.995)),
        ("Search", "Edit", "SearchBox", (0.455, 0.955, 0.545, 0.995)),
        ("File Explorer", "Button", "Taskbar_Explorer", (0.55, 0.955, 0.58, 0.995)),
        ("Desktop Workspace", "Document", "DesktopCanvas", (0.02, 0.04, 0.94, 0.92)),
    ]
    elements: list[UIElementInfo] = []
    for name, ctype, aid, (fx1, fy1, fx2, fy2) in specs:
        l = mon_l + int(round(fx1 * mon_w))
        t = mon_t + int(round(fy1 * mon_h))
        r = mon_l + int(round(fx2 * mon_w))
        b = mon_t + int(round(fy2 * mon_h))
        nx, ny = _norm_center(l, t, r, b, monitor_rect)
        elements.append(
            UIElementInfo(
                name=name,
                control_type=ctype,
                automation_id=aid,
                rect=(l, t, r, b),
                norm_x=nx,
                norm_y=ny,
                is_enabled=True,
            )
        )
    return elements


class UIAInspector:
    """Dedicated COM-MTA thread wrapper around ``CUIAutomation8`` + ``IUIAutomationCacheRequest``.

    Also exported as ``UIAutomationReader``.
    """

    def __init__(self, *, timeout_s: float = 0.75) -> None:
        self._timeout_s = max(0.1, float(timeout_s))
        self._closed = False
        self._lock = threading.Lock()
        self._last_password_rects: list[tuple[int, int, int, int]] = []

        # Optional mock overrides for testing on Linux/Windows CI
        self._use_mock: bool = False
        self._mock_title: str = "Desktop — Windows 11 (Mock)"
        self._mock_process: str = "explorer.exe"
        self._mock_elements: list[UIElementInfo] | None = None
        self._mock_password_rects: list[tuple[int, int, int, int]] = []

        # Dedicated COM-MTA thread state (Windows only)
        self._is_windows = sys.platform == "win32"
        self._tasks: queue.Queue[tuple[Callable[[], Any], concurrent.futures.Future[Any]] | None] = (
            queue.Queue()
        )
        self._worker_thread: threading.Thread | None = None
        self._uia_ready = False
        self._uia_module: Any = None
        self._uia: Any = None
        self._cache_req: Any = None
        self._interactive_cond: Any = None

        if self._is_windows:
            self._start_com_thread()

    # ------------------------------------------------------------------
    # Dedicated COM-MTA worker thread lifecycle
    # ------------------------------------------------------------------

    def _start_com_thread(self) -> None:
        ready_evt = threading.Event()

        def _loop() -> None:
            ole32 = None
            com_initialized = False
            try:
                ole32 = ctypes.oledll.ole32
                hr = ole32.CoInitializeEx(None, COINIT_MULTITHREADED)
                # S_OK (0) or S_FALSE (1) means we own a CoUninitialize call
                com_initialized = hr in (0, 1)
                self._init_uia_objects()
            except Exception as exc:
                logger.warning("COM-MTA UIA initialization failed (using fallback): %s", exc)
            finally:
                ready_evt.set()

            while True:
                item = self._tasks.get()
                if item is None:
                    break
                fn, fut = item
                if fut.set_running_or_notify_cancel():
                    try:
                        fut.set_result(fn())
                    except Exception as exc:
                        fut.set_exception(exc)

            self._uia = None
            self._cache_req = None
            self._interactive_cond = None
            if com_initialized and ole32 is not None:
                try:
                    ole32.CoUninitialize()
                except Exception:
                    pass

        self._worker_thread = threading.Thread(
            target=_loop,
            name="AetherCOM-UIA",
            daemon=True,
        )
        self._worker_thread.start()
        ready_evt.wait(timeout=3.0)

    def _init_uia_objects(self) -> None:
        import comtypes.client  # type: ignore[import-not-found]

        uia_mod = comtypes.client.GetModule("UIAutomationCore.dll")
        # Prefer CUIAutomation8 on Windows 11 (supports timeouts), fallback to CUIAutomation
        try:
            uia = comtypes.client.CreateObject(
                uia_mod.CUIAutomation8,
                interface=uia_mod.IUIAutomation,
            )
        except Exception:
            uia = comtypes.client.CreateObject(
                uia_mod.CUIAutomation,
                interface=uia_mod.IUIAutomation,
            )

        cache_req = uia.CreateCacheRequest()
        for prop_id in (
            UIA_BoundingRectanglePropertyId,
            UIA_ControlTypePropertyId,
            UIA_NamePropertyId,
            UIA_IsEnabledPropertyId,
            UIA_AutomationIdPropertyId,
            UIA_IsPasswordPropertyId,
            UIA_IsOffscreenPropertyId,
            UIA_ValueValuePropertyId,
        ):
            cache_req.AddProperty(prop_id)
        cache_req.TreeScope = uia_mod.TreeScope_Element

        c_enabled = uia.CreatePropertyCondition(UIA_IsEnabledPropertyId, True)
        c_onscreen = uia.CreatePropertyCondition(UIA_IsOffscreenPropertyId, False)
        interactive_cond = uia.CreateAndCondition(c_enabled, c_onscreen)

        self._uia_module = uia_mod
        self._uia = uia
        self._cache_req = cache_req
        self._interactive_cond = interactive_cond
        self._uia_ready = True

    def _submit_com(self, fn: Callable[[], Any]) -> Any:
        if self._closed or self._worker_thread is None or not self._worker_thread.is_alive():
            return None
        fut: concurrent.futures.Future[Any] = concurrent.futures.Future()
        self._tasks.put((fn, fut))
        return fut.result(timeout=self._timeout_s)

    # ------------------------------------------------------------------
    # Public API
    # ------------------------------------------------------------------

    @property
    def last_password_rects(self) -> list[tuple[int, int, int, int]]:
        """Physical bounding boxes of password controls seen on the last scan."""
        with self._lock:
            return list(self._last_password_rects)

    def set_mock_state(
        self,
        *,
        title: str | None = None,
        process_name: str | None = None,
        elements: list[UIElementInfo] | None = None,
        password_rects: list[tuple[int, int, int, int]] | None = None,
    ) -> None:
        """Configure deterministic mock responses for Linux/Windows CI unit tests."""
        with self._lock:
            self._use_mock = True
            if title is not None:
                self._mock_title = title
            if process_name is not None:
                self._mock_process = process_name
            if elements is not None:
                self._mock_elements = list(elements)
            if password_rects is not None:
                self._mock_password_rects = list(password_rects)
                self._last_password_rects = list(password_rects)

    def get_active_window(self) -> tuple[str, str]:
        """Return ``(active_window_title, active_process_name)``."""
        if not self._is_windows or self._use_mock:
            with self._lock:
                return self._mock_title, self._mock_process
        _, title, process_name = _get_foreground_window_win32()
        return title, process_name

    def extract_foreground(
        self,
        monitor_rect: tuple[int, int, int, int] | None = None,
        max_elements: int = 100,
    ) -> tuple[str, str, list[UIElementInfo]]:
        """Extract foreground window metadata and normalized interactive UIA controls.

        Args:
            monitor_rect: ``(left, top, width, height)`` in physical pixels.
                Defaults to the virtual screen rectangle when omitted.
            max_elements: Maximum number of interactive ``UIElementInfo`` nodes.

        Returns:
            ``(active_window_title, active_process_name, elements)``
        """
        rect = monitor_rect if monitor_rect is not None else get_virtual_screen_rect()
        limit = max(1, int(max_elements))

        if not self._is_windows or self._use_mock:
            with self._lock:
                title = self._mock_title
                proc = self._mock_process
                elems = (
                    list(self._mock_elements)
                    if self._mock_elements is not None
                    else _default_mock_elements(rect)
                )
                self._last_password_rects = list(self._mock_password_rects)
            return title, proc, elems[:limit]

        hwnd, title, proc = _get_foreground_window_win32()
        if not hwnd or not self._uia_ready:
            with self._lock:
                self._last_password_rects = []
            return title, proc, []

        def _extract_on_com_thread() -> tuple[list[UIElementInfo], list[tuple[int, int, int, int]]]:
            elements: list[UIElementInfo] = []
            pw_rects: list[tuple[int, int, int, int]] = []
            root = self._uia.ElementFromHandle(hwnd)
            if not root:
                return elements, pw_rects

            found = root.FindAllBuildCache(
                self._uia_module.TreeScope_Subtree,
                self._interactive_cond,
                self._cache_req,
            )
            if not found:
                return elements, pw_rects

            total = int(found.Length)
            for idx in range(total):
                if len(elements) >= limit:
                    break
                el = found.GetElement(idx)
                try:
                    r = el.CachedBoundingRectangle
                    left, top, right, bottom = int(r.left), int(r.top), int(r.right), int(r.bottom)
                except Exception:
                    continue
                if (right - left) <= 2 or (bottom - top) <= 2:
                    continue

                is_password = False
                try:
                    is_password = bool(el.GetCachedPropertyValue(UIA_IsPasswordPropertyId))
                except Exception:
                    is_password = False
                if is_password:
                    pw_rects.append((left, top, right, bottom))

                try:
                    ctype = int(el.CachedControlType)
                except Exception:
                    continue
                role = INTERACTIVE_CONTROL_TYPES.get(ctype)
                if not role:
                    continue

                name = ""
                auto_id = ""
                try:
                    name = (el.CachedName or "").strip()
                except Exception:
                    pass
                try:
                    auto_id = (el.CachedAutomationId or "").strip()
                except Exception:
                    pass

                if not name and not auto_id and role not in ("Edit", "Document"):
                    continue

                is_enabled = True
                try:
                    is_enabled = bool(el.CachedIsEnabled)
                except Exception:
                    pass

                nx, ny = _norm_center(left, top, right, bottom, rect)
                elements.append(
                    UIElementInfo(
                        name=name[:80],
                        control_type=role,
                        automation_id=auto_id[:48],
                        rect=(left, top, right, bottom),
                        norm_x=nx,
                        norm_y=ny,
                        is_enabled=is_enabled,
                    )
                )
            return elements, pw_rects

        try:
            result = self._submit_com(_extract_on_com_thread)
            if result is None:
                return title, proc, []
            elements, pw_rects = result
            with self._lock:
                self._last_password_rects = pw_rects
            return title, proc, elements
        except concurrent.futures.TimeoutError:
            logger.debug("UIA foreground extraction timed out after %.2fs", self._timeout_s)
            return title, proc, []
        except Exception as exc:
            logger.debug("UIA foreground extraction failed: %s", exc)
            return title, proc, []

    def invoke_element(self, automation_id: str, name: str = "") -> bool:
        """Directly invoke a UIA control by ``automation_id`` and/or ``name`` (0-token)."""
        target_aid = (automation_id or "").strip()
        target_name = (name or "").strip()
        if not target_aid and not target_name:
            return False

        if not self._is_windows or self._use_mock:
            _, _, elems = self.extract_foreground()
            for el in elems:
                if target_aid and el.automation_id == target_aid:
                    return True
                if target_name and el.name.lower() == target_name.lower():
                    return True
            return False

        hwnd, _, _ = _get_foreground_window_win32()
        if not hwnd or not self._uia_ready:
            return False

        def _invoke_on_com_thread() -> bool:
            root = self._uia.ElementFromHandle(hwnd)
            if not root:
                return False

            conditions = [self._uia.CreatePropertyCondition(UIA_IsEnabledPropertyId, True)]
            if target_aid:
                conditions.append(
                    self._uia.CreatePropertyCondition(UIA_AutomationIdPropertyId, target_aid)
                )
            if target_name:
                conditions.append(
                    self._uia.CreatePropertyCondition(UIA_NamePropertyId, target_name)
                )

            cond = conditions[0]
            for extra in conditions[1:]:
                cond = self._uia.CreateAndCondition(cond, extra)

            el = root.FindFirst(self._uia_module.TreeScope_Subtree, cond)
            if not el:
                return False

            # Try InvokePattern -> TogglePattern -> SelectionItemPattern
            for pattern_id, iface_name, method_name in (
                (UIA_InvokePatternId, "IUIAutomationInvokePattern", "Invoke"),
                (UIA_TogglePatternId, "IUIAutomationTogglePattern", "Toggle"),
                (UIA_SelectionItemPatternId, "IUIAutomationSelectionItemPattern", "Select"),
            ):
                try:
                    raw_pat = el.GetCurrentPattern(pattern_id)
                    if raw_pat:
                        iface = getattr(self._uia_module, iface_name)
                        pat = raw_pat.QueryInterface(iface)
                        getattr(pat, method_name)()
                        return True
                except Exception:
                    continue
            return False

        try:
            return bool(self._submit_com(_invoke_on_com_thread))
        except Exception as exc:
            logger.debug("UIA invoke_element(%r, %r) failed: %s", target_aid, target_name, exc)
            return False

    def close(self) -> None:
        """Shut down the COM-MTA worker thread cleanly."""
        if self._closed:
            return
        self._closed = True
        if self._worker_thread is not None and self._worker_thread.is_alive():
            self._tasks.put(None)
            self._worker_thread.join(timeout=2.0)


# Alias matching both ARCHITECTURE.md (UIAInspector) and brief #7 (UIAutomationReader)
UIAutomationReader = UIAInspector

__all__ = [
    "INTERACTIVE_CONTROL_TYPES",
    "UIAInspector",
    "UIAutomationReader",
    "UIA_AutomationIdPropertyId",
    "UIA_BoundingRectanglePropertyId",
    "UIA_ControlTypePropertyId",
    "UIA_IsEnabledPropertyId",
    "UIA_IsOffscreenPropertyId",
    "UIA_IsPasswordPropertyId",
    "UIA_NamePropertyId",
    "UIA_ValueValuePropertyId",
]
