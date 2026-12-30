@echo off
setlocal
cd /d "%~dp0" || exit /b 1
set "HIAI_BIN=%~dp0hiai.exe"
if not exist "%HIAI_BIN%" set "HIAI_BIN=%~dp0dist\HIAI-0.9.4-pre.2\hiai.exe"
if not exist "%HIAI_BIN%" set "HIAI_BIN=%~dp0target\release\hiai.exe"
if not exist "%HIAI_BIN%" (
  echo HIAI executable not found. Extract the full package or run cargo build --release --locked.
  pause
  exit /b 1
)
"%HIAI_BIN%" ui --all
if errorlevel 1 pause
