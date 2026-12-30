@echo off
setlocal DisableDelayedExpansion
cd /d "%~dp0" || exit /b 1
set "HIAI_BIN=%~dp0hiai.exe"
if not exist "%HIAI_BIN%" set "HIAI_BIN=%~dp0dist\HIAI-0.9.4-pre.1\hiai.exe"
if not exist "%HIAI_BIN%" set "HIAI_BIN=%~dp0target\release\hiai.exe"
if not exist "%HIAI_BIN%" (
  echo HIAI executable not found. Extract the full package first.
  pause
  exit /b 1
)
echo HIAI read-only board. Keep this window open. Press Ctrl+C to stop.
echo The address below is private. Use it only on this PC.
"%HIAI_BIN%" board --port 17472
if errorlevel 1 pause
