@echo off
setlocal EnableExtensions EnableDelayedExpansion
chcp 65001 >nul 2>&1

title Aether — Windows 11 1-Click Setup
set "ROOT=%~dp0"
if "%ROOT:~-1%"=="\" set "ROOT=%ROOT:~0,-1%"
cd /d "%ROOT%"

echo.
echo  ============================================================
echo    A E T H E R   —   Windows 11 Multi-Cursor Desktop AI
echo    1-Click Setup
echo  ============================================================
echo.

REM ------------------------------------------------------------------
REM 1. Locate Python 3.11+ (prefers py launcher, falls back to python)
REM ------------------------------------------------------------------
set "PY_CMD="
where py >nul 2>&1
if not errorlevel 1 (
    py -3 -c "import sys; raise SystemExit(0 if sys.version_info >= (3, 11) else 1)" >nul 2>&1
    if not errorlevel 1 (
        set "PY_CMD=py -3"
    )
)

if not defined PY_CMD (
    where python >nul 2>&1
    if not errorlevel 1 (
        python -c "import sys; raise SystemExit(0 if sys.version_info >= (3, 11) else 1)" >nul 2>&1
        if not errorlevel 1 (
            set "PY_CMD=python"
        )
    )
)

if not defined PY_CMD (
    echo  [ERROR] Python 3.11 or newer was not found on your PATH.
    echo.
    echo  Please install Python 3.11+ from:
    echo    https://www.python.org/downloads/windows/
    echo  (Be sure to check "Add python.exe to PATH" during installation.)
    echo.
    pause
    exit /b 1
)

for /f "delims=" %%V in ('%PY_CMD% -c "import sys; print(f'{sys.version_info.major}.{sys.version_info.minor}.{sys.version_info.micro}')"') do set "PY_VER=%%V"
echo  [1/4] Found Python %PY_VER% (%PY_CMD%)

REM ------------------------------------------------------------------
REM 2. Create isolated .venv
REM ------------------------------------------------------------------
set "VENV_DIR=%ROOT%\.venv"
set "VENV_PY=%VENV_DIR%\Scripts\python.exe"

if not exist "%VENV_PY%" (
    echo  [2/4] Creating virtual environment in .venv ...
    %PY_CMD% -m venv "%VENV_DIR%"
    if errorlevel 1 (
        echo  [ERROR] Failed to create virtual environment.
        pause
        exit /b 1
    )
) else (
    echo  [2/4] Reusing existing virtual environment (.venv)
)

REM ------------------------------------------------------------------
REM 3. Upgrade pip / wheel / setuptools
REM ------------------------------------------------------------------
echo  [3/4] Upgrading pip and build tooling ...
"%VENV_PY%" -m pip install --upgrade pip setuptools wheel --quiet
if errorlevel 1 (
    echo  [WARN] pip upgrade reported a warning; continuing with current pip.
)

REM ------------------------------------------------------------------
REM 4. Install dependencies (graceful fallback for optional DXGI pkg)
REM ------------------------------------------------------------------
echo  [4/4] Installing Aether dependencies from requirements.txt ...
"%VENV_PY%" -m pip install -r "%ROOT%\requirements.txt"
if errorlevel 1 (
    echo.
    echo  [WARN] Full requirements install hit an optional Windows package error.
    echo         Installing core packages individually (mss fallback stays active)...
    "%VENV_PY%" -m pip install PySide6>=6.7.0 pydantic>=2.7.0 google-genai>=1.0.0 aiohttp>=3.9.0 Pillow>=10.3.0 numpy>=1.26.0 PyYAML>=6.0.1 python-dotenv>=1.0.1 mss>=9.0.1
    if errorlevel 1 (
        echo  [ERROR] Core dependency installation failed. Check internet connection and retry.
        pause
        exit /b 1
    )
    "%VENV_PY%" -m pip install comtypes>=1.4.0 >nul 2>&1
    "%VENV_PY%" -m pip install dxcam>=0.0.5 >nul 2>&1
)

echo.
echo  [INFO] Optional FL Studio MIDI/Audio extras (mido, python-rtmidi, scipy,
echo         pyloudnorm, soundcard) can be installed anytime with:
echo           .venv\Scripts\pip.exe install -e ".[fl]"
echo.
echo  ============================================================
echo    Setup complete!
echo  ============================================================
echo.
echo  Next steps:
echo    1. Double-click  run.bat --demo   (zero-key live 1 -^> 5 -^> 1 cursor preview)
echo    2. Double-click  run.bat          (launches the right-side liquid dock)
echo    3. Press Ctrl+Space  -^>  Settings -^> Gemini Keys
echo       Paste 1–5 free Google AI Studio keys (from separate GCP projects)
echo    4. Emergency stop anytime: double-tap Esc (Esc x2)
echo.
pause
exit /b 0
