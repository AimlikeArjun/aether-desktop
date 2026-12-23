# -*- mode: python ; coding: utf-8 -*-
"""PyInstaller build specification for Aether (Windows 11 native GUI executable).

Build modes (controlled via AETHER_ONEFILE env var):
- AETHER_ONEFILE=1 (default): Single standalone portable `dist/Aether.exe`
- AETHER_ONEFILE=0:           Fast-startup folder build `dist/Aether/Aether.exe`
                              (zipped as `Aether-Windows-x64.zip` in CI)

Usage:
    pyinstaller --clean --noconfirm Aether.spec
"""

from __future__ import annotations

import os
import sys
from pathlib import Path

from PyInstaller.utils.hooks import collect_data_files, collect_submodules

ROOT = Path(SPECPATH).resolve()
ONEFILE = os.environ.get("AETHER_ONEFILE", "1").strip().lower() not in ("0", "false", "no", "dir", "onedir")

ICON_PATH = ROOT / "assets" / "aether.ico"
ICON_STR = str(ICON_PATH) if ICON_PATH.is_file() else None


def _safe_collect_submodules(package: str) -> list[str]:
    try:
        return collect_submodules(package)
    except Exception:
        return []


def _safe_collect_data_files(package: str) -> list[tuple[str, str]]:
    try:
        return collect_data_files(package)
    except Exception:
        return []


# Bundled runtime data files: Expert Packs (yaml/md/json/pyscript) + App Icon assets
datas: list[tuple[str, str]] = [
    (str(ROOT / "aether" / "experts"), os.path.join("aether", "experts")),
    (str(ROOT / "assets"), "assets"),
]
datas += _safe_collect_data_files("certifi")
datas += _safe_collect_data_files("google.genai")

# Explicit hidden imports for dynamically loaded SDKs, Qt SVG, and Win32 capture/COM
hiddenimports: list[str] = [
    "google",
    "google.genai",
    "google.genai.types",
    "pydantic",
    "pydantic_core",
    "PySide6.QtCore",
    "PySide6.QtGui",
    "PySide6.QtWidgets",
    "PySide6.QtSvg",
    "mss",
    "yaml",
    "dotenv",
    "PIL",
    "PIL.Image",
    "PIL.ImageDraw",
    "PIL.ImageFilter",
    "numpy",
    "aiohttp",
    "httpx",
    "httpcore",
    "certifi",
]

if sys.platform == "win32":
    hiddenimports += [
        "dxcam",
        "comtypes",
        "comtypes.client",
        "comtypes.stream",
        "mss.windows",
    ]
    hiddenimports += _safe_collect_submodules("dxcam")
    hiddenimports += _safe_collect_submodules("comtypes")

hiddenimports += _safe_collect_submodules("aether")
hiddenimports += _safe_collect_submodules("google.genai")
hiddenimports += _safe_collect_submodules("pydantic")

# Deduplicate while preserving order
hiddenimports = list(dict.fromkeys(hiddenimports))

# Exclude heavy dev / unused toolkits to keep Aether.exe lean & fast to launch
excludes: list[str] = [
    "tkinter",
    "_tkinter",
    "matplotlib",
    "scipy.tests",
    "pytest",
    "_pytest",
    "unittest",
    "test",
    "PySide6.QtWebEngineCore",
    "PySide6.QtWebEngineWidgets",
    "PySide6.QtWebEngineQuick",
    "PySide6.QtQml",
    "PySide6.QtQuick",
    "PySide6.QtQuickWidgets",
    "PySide6.Qt3DCore",
    "PySide6.Qt3DRender",
    "PySide6.Qt3DInput",
    "PySide6.Qt3DLogic",
    "PySide6.Qt3DExtras",
    "PySide6.QtMultimedia",
    "PySide6.QtMultimediaWidgets",
    "PySide6.QtCharts",
    "PySide6.QtDataVisualization",
    "PySide6.QtDesigner",
    "PySide6.QtHelp",
    "PySide6.QtPdf",
    "PySide6.QtPdfWidgets",
    "PySide6.QtSql",
    "PySide6.QtBluetooth",
    "PySide6.QtNfc",
    "PySide6.QtPositioning",
    "PySide6.QtSensors",
    "PySide6.QtSerialPort",
    "PySide6.QtTest",
]

a = Analysis(
    [str(ROOT / "aether" / "__main__.py")],
    pathex=[str(ROOT)],
    binaries=[],
    datas=datas,
    hiddenimports=hiddenimports,
    hookspath=[],
    hooksconfig={},
    runtime_hooks=[],
    excludes=excludes,
    noarchive=False,
    optimize=0,
)

pyz = PYZ(a.pure)

if ONEFILE:
    exe = EXE(
        pyz,
        a.scripts,
        a.binaries,
        a.datas,
        [],
        name="Aether",
        debug=False,
        bootloader_ignore_signals=False,
        strip=False,
        upx=False,
        upx_exclude=[],
        runtime_tmpdir=None,
        console=False,
        disable_windowed_traceback=False,
        argv_emulation=False,
        target_arch=None,
        codesign_identity=None,
        entitlements_file=None,
        icon=ICON_STR,
    )
else:
    exe = EXE(
        pyz,
        a.scripts,
        [],
        exclude_binaries=True,
        name="Aether",
        debug=False,
        bootloader_ignore_signals=False,
        strip=False,
        upx=False,
        console=False,
        disable_windowed_traceback=False,
        argv_emulation=False,
        target_arch=None,
        codesign_identity=None,
        entitlements_file=None,
        icon=ICON_STR,
    )
    coll = COLLECT(
        exe,
        a.binaries,
        a.datas,
        strip=False,
        upx=False,
        upx_exclude=[],
        name="Aether",
    )
