@echo off
setlocal
rem S2T launcher - starts the tray app without a console window.
rem This whole folder (rust\) is self-contained and can be moved anywhere.
cd /d "%~dp0"
set "S2T_EXE=%~dp0target\release\RustVoiceDesktop.exe"
if not exist "%S2T_EXE%" (
  echo S2T binary not found - building with Cargo...
  set "CARGO_TARGET_DIR=%~dp0target"
  cargo build --release --locked
  if errorlevel 1 (
    echo Build failed. See the cargo output above.
    pause
    exit /b 1
  )
)
rem Stop any older S2T instance so the current build runs.
call "%~dp0stop.bat" >nul 2>&1
start "" "%S2T_EXE%"
exit /b 0
