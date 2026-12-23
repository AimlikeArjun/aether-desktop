@echo off
setlocal EnableExtensions
chcp 65001 >nul 2>&1

set "ROOT=%~dp0"
if "%ROOT:~-1%"=="\" set "ROOT=%ROOT:~0,-1%"
cd /d "%ROOT%"

set "VENV_PYW=%ROOT%\.venv\Scripts\pythonw.exe"
set "VENV_PY=%ROOT%\.venv\Scripts\python.exe"

if not exist "%VENV_PY%" (
    echo.
    echo  [Aether] Virtual environment not found.
    echo           Please run setup.bat first!
    echo.
    pause
    exit /b 1
)

REM Keep console attached for CLI / diagnostic flags
set "USE_CONSOLE=0"
for %%A in (%*) do (
    if /I "%%~A"=="--headless" set "USE_CONSOLE=1"
    if /I "%%~A"=="--install-fl-bridge" set "USE_CONSOLE=1"
    if /I "%%~A"=="--version" set "USE_CONSOLE=1"
    if /I "%%~A"=="--help" set "USE_CONSOLE=1"
    if /I "%%~A"=="-h" set "USE_CONSOLE=1"
    if /I "%%~A"=="--debug" set "USE_CONSOLE=1"
)

if "%USE_CONSOLE%"=="1" (
    "%VENV_PY%" -m aether %*
    exit /b %errorlevel%
)

REM GUI mode: prefer windowless pythonw.exe, fall back cleanly to python.exe
if exist "%VENV_PYW%" (
    start "" "%VENV_PYW%" -m aether %*
    exit /b 0
)

"%VENV_PY%" -m aether %*
exit /b %errorlevel%
