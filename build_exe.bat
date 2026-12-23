@echo off
setlocal EnableExtensions EnableDelayedExpansion
chcp 65001 >nul 2>&1

title Aether — Build Windows Executable
set "ROOT=%~dp0"
if "%ROOT:~-1%"=="\" set "ROOT=%ROOT:~0,-1%"
cd /d "%ROOT%"

echo.
echo  ============================================================
echo    A E T H E R   —   Windows Native .exe Builder
echo  ============================================================
echo.

REM Support optional --onedir flag for fastest startup folder build
set "AETHER_ONEFILE=1"
if /I "%~1"=="--onedir" set "AETHER_ONEFILE=0"

REM Ensure virtual environment exists
set "VENV_PY=%ROOT%\.venv\Scripts\python.exe"
if not exist "%VENV_PY%" (
    echo  [INFO] .venv not found. Running setup.bat first...
    call "%ROOT%\setup.bat"
    if errorlevel 1 (
        echo  [ERROR] Setup failed. Cannot build Aether.exe.
        pause
        exit /b 1
    )
)

echo  [1/3] Ensuring PyInstaller is installed...
"%VENV_PY%" -m pip install --upgrade "pyinstaller>=6.10.0" --quiet
if errorlevel 1 (
    echo  [ERROR] Failed to install PyInstaller.
    pause
    exit /b 1
)

echo  [2/3] Cleaning previous build artifacts...
if exist "%ROOT%\build" rmdir /s /q "%ROOT%\build"
if "%AETHER_ONEFILE%"=="1" (
    if exist "%ROOT%\dist\Aether.exe" del /f /q "%ROOT%\dist\Aether.exe"
) else (
    if exist "%ROOT%\dist\Aether" rmdir /s /q "%ROOT%\dist\Aether"
)

if "%AETHER_ONEFILE%"=="1" (
    echo  [3/3] Building standalone dist\Aether.exe ...
) else (
    echo  [3/3] Building fast-startup folder dist\Aether\Aether.exe ...
)

"%VENV_PY%" -m PyInstaller --clean --noconfirm "%ROOT%\Aether.spec"
if errorlevel 1 (
    echo.
    echo  [ERROR] PyInstaller build failed. See output above.
    pause
    exit /b 1
)

echo.
echo  ============================================================
echo    Build complete!
echo  ============================================================
echo.
if "%AETHER_ONEFILE%"=="1" (
    echo  Output: %ROOT%\dist\Aether.exe
    echo  Double-click dist\Aether.exe to launch Aether with zero terminal!
) else (
    echo  Output: %ROOT%\dist\Aether\Aether.exe
    echo  Fastest startup mode! Zip dist\Aether\ to share.
)
echo.
pause
exit /b 0
