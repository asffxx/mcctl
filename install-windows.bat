@echo off
rem One-click launcher for install-windows.ps1 (no admin required).
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0install-windows.ps1" %*
if errorlevel 1 pause
