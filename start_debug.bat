@echo off
setlocal
rem S2T debug launcher - starts the app, then shows the tail of the local log.
rem The app logs to %APPDATA%\S2T\s2t.log (never transcript text).
cd /d "%~dp0"
set "S2T_EXE=%~dp0target\release\RustVoiceDesktop.exe"
if not exist "%S2T_EXE%" (
  echo Building S2T with the 25%% CPU budget...
  powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0cargo25.ps1" build --release
  if errorlevel 1 exit /b 1
)
call "%~dp0stop.bat" >nul 2>&1
start "" "%S2T_EXE%"
echo S2T started. Waiting 6 seconds for the model to load...
timeout /t 6 /nobreak >nul
echo.
echo --- tail of %APPDATA%\S2T\s2t.log ---
powershell -NoProfile -Command "if (Test-Path (Join-Path $env:APPDATA 'S2T\s2t.log')) { Get-Content (Join-Path $env:APPDATA 'S2T\s2t.log') -Tail 12 } else { 'log not found' }"
echo.
pause
