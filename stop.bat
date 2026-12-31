@echo off
setlocal
rem RustVoice Desktop stop - closes the current or legacy tray app.
powershell -NoProfile -ExecutionPolicy Bypass -Command "$procs = Get-Process -Name 'RustVoiceDesktop','s2t' -ErrorAction SilentlyContinue; if ($procs) { $procs | ForEach-Object { Stop-Process -Id $_.Id -Force -ErrorAction SilentlyContinue }; Write-Host ('S2T stopped (' + @($procs).Count + ' process(es)).') } else { Write-Host 'S2T is not running.' }"
exit /b 0
